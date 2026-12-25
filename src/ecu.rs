//! Simulated legacy ECU: UDS (ISO 14229) over DoIP (ISO 13400-2).
//!
//! It reports the same simulated vehicle as the native SOVD components, but
//! speaks only the classic protocols. The service encodings and trouble codes
//! follow `FLXC1000`, the fictional ECU whose diagnostic description ships with
//! the OpenSOVD Classic Diagnostic Adapter. Its description has no entries for
//! this vehicle, so the meaning of the values is borrowed:
//!
//! - DID F200 "PowerConsumption" carries the cooling fan power in watts.
//! - The generic trouble codes stand for the vehicle faults, see [`uds_code`].

use std::{io, net::SocketAddr, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};

use crate::{
    providers::{SharedVehicle, describe},
    sim::{Dtc, FaultRecord, Vehicle, round1},
};

pub const VIN: &str = "SIMULATED00000001";
const LOGICAL_ADDRESS: u16 = 0x1000;
const FUNCTIONAL_ADDRESS: u16 = 0xFFFF;
/// Identifies the variant `FLXC1000_App_0101`.
const VARIANT: [u8; 3] = [0x00, 0x01, 0x01];
const FAN_POWER_W: f64 = 400.0;
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(2);

const DOIP_VERSION: u8 = 0x02;
const MAX_PAYLOAD: usize = 4096;
const VEHICLE_ANNOUNCEMENT: u16 = 0x0004;
const ROUTING_ACTIVATION_REQUEST: u16 = 0x0005;
const ROUTING_ACTIVATION_RESPONSE: u16 = 0x0006;
const ALIVE_CHECK_REQUEST: u16 = 0x0007;
const ALIVE_CHECK_RESPONSE: u16 = 0x0008;
const DIAGNOSTIC_MESSAGE: u16 = 0x8001;
const DIAGNOSTIC_ACK: u16 = 0x8002;
const DIAGNOSTIC_NACK: u16 = 0x8003;

/// UDS negative response codes.
mod nrc {
    pub const SERVICE_NOT_SUPPORTED: u8 = 0x11;
    pub const SUB_FUNCTION_NOT_SUPPORTED: u8 = 0x12;
    pub const INCORRECT_LENGTH: u8 = 0x13;
    pub const REQUEST_OUT_OF_RANGE: u8 = 0x31;
}

/// Serves testers on `listener` and announces the ECU to `announce_to`.
pub async fn serve(
    vehicle: SharedVehicle,
    listener: TcpListener,
    announce_to: SocketAddr,
) -> io::Result<()> {
    let udp = UdpSocket::bind((listener.local_addr()?.ip(), 0)).await?;
    let mut announce = tokio::time::interval(ANNOUNCE_INTERVAL);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                let vehicle = vehicle.clone();
                tokio::spawn(async move {
                    tracing::info!(%peer, "Tester connected to the legacy ECU");
                    let result = connection(vehicle, stream).await;
                    tracing::info!(%peer, ?result, "Tester disconnected from the legacy ECU");
                });
            }
            // Announcing repeatedly lets the adapter start before or after us.
            // Nobody listening is normal, so send errors do not matter.
            _ = announce.tick() => {
                let _ = udp.send_to(&announcement(), announce_to).await;
            }
        }
    }
}

fn frame(payload_type: u16, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).expect("payloads are small");
    let mut out = vec![DOIP_VERSION, !DOIP_VERSION];
    out.extend(payload_type.to_be_bytes());
    out.extend(length.to_be_bytes());
    out.extend(payload);
    out
}

fn announcement() -> Vec<u8> {
    const EID_AND_GID: [u8; 12] = [0x02, 0, 0, 0, 0x10, 0, 0x02, 0, 0, 0, 0x10, 0];
    let mut payload = VIN.as_bytes().to_vec();
    payload.extend(LOGICAL_ADDRESS.to_be_bytes());
    payload.extend(EID_AND_GID);
    payload.push(0x00); // no further action required
    frame(VEHICLE_ANNOUNCEMENT, &payload)
}

async fn connection(vehicle: SharedVehicle, mut stream: TcpStream) -> io::Result<()> {
    // Replies are small, so do not wait to fill packets.
    stream.set_nodelay(true)?;
    let mut session = DEFAULT_SESSION;
    let mut activated = false;
    loop {
        let mut header = [0; 8];
        match stream.read_exact(&mut header).await {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            other => other?,
        };
        let [version, inverse, t0, t1, l0, l1, l2, l3] = header;
        let length = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
        if version != !inverse || length > MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid DoIP header",
            ));
        }
        let mut payload = vec![0; length];
        stream.read_exact(&mut payload).await?;

        for reply in handle_doip(
            &vehicle,
            &mut session,
            &mut activated,
            u16::from_be_bytes([t0, t1]),
            &payload,
        ) {
            stream.write_all(&reply).await?;
        }
    }
}

/// Returns the frames that answer one DoIP message.
fn handle_doip(
    vehicle: &SharedVehicle,
    session: &mut u8,
    activated: &mut bool,
    payload_type: u16,
    payload: &[u8],
) -> Vec<Vec<u8>> {
    let ecu = LOGICAL_ADDRESS.to_be_bytes();
    match (payload_type, payload) {
        (ROUTING_ACTIVATION_REQUEST, [s0, s1, ..]) => {
            *activated = true;
            let mut reply = vec![*s0, *s1, ecu[0], ecu[1], 0x10];
            reply.extend([0; 4]);
            vec![frame(ROUTING_ACTIVATION_RESPONSE, &reply)]
        }
        (ALIVE_CHECK_REQUEST, _) => vec![frame(ALIVE_CHECK_RESPONSE, &ecu)],
        (DIAGNOSTIC_MESSAGE, [s0, s1, t0, t1, request @ ..]) if *activated => {
            let target = u16::from_be_bytes([*t0, *t1]);
            if target != LOGICAL_ADDRESS && target != FUNCTIONAL_ADDRESS {
                const UNKNOWN_TARGET: u8 = 0x03;
                return vec![frame(
                    DIAGNOSTIC_NACK,
                    &[*t0, *t1, *s0, *s1, UNKNOWN_TARGET],
                )];
            }
            let mut replies = vec![frame(DIAGNOSTIC_ACK, &[*t0, *t1, *s0, *s1, 0x00])];
            if let Some(response) = handle_uds(&mut vehicle.lock(), session, request) {
                let mut reply = vec![ecu[0], ecu[1], *s0, *s1];
                reply.extend(response);
                replies.push(frame(DIAGNOSTIC_MESSAGE, &reply));
            }
            replies
        }
        _ => Vec::new(),
    }
}

const DEFAULT_SESSION: u8 = 0x01;

/// Answers one UDS request. `None` means that no response is sent.
fn handle_uds(vehicle: &mut Vehicle, session: &mut u8, request: &[u8]) -> Option<Vec<u8>> {
    let service = *request.first()?;
    // Services with a sub-function can ask for silence on success.
    let suppress = matches!(service, 0x10 | 0x3E) && request.get(1).is_some_and(|b| b & 0x80 != 0);
    match uds_response(vehicle, session, request) {
        Ok(_) if suppress => None,
        Ok(data) => Some([&[service + 0x40], data.as_slice()].concat()),
        Err(code) => Some(vec![0x7F, service, code]),
    }
}

fn uds_response(vehicle: &mut Vehicle, session: &mut u8, request: &[u8]) -> Result<Vec<u8>, u8> {
    match request {
        [0x10, sub] => match sub & 0x7F {
            // Default, programming and extended session.
            requested @ 0x01..=0x03 => {
                *session = requested;
                // P2 is 50 ms, P2* is 5000 ms in steps of 10 ms.
                Ok(vec![requested, 0x00, 0x32, 0x01, 0xF4])
            }
            _ => Err(nrc::SUB_FUNCTION_NOT_SUPPORTED),
        },
        [0x3E, sub] if sub & 0x7F == 0 => Ok(vec![0x00]),
        [0x22, d0, d1] => {
            let value = read_did(vehicle, *session, u16::from_be_bytes([*d0, *d1]))
                .ok_or(nrc::REQUEST_OUT_OF_RANGE)?;
            Ok([&[*d0, *d1], value.as_slice()].concat())
        }
        [0x14, 0xFF, 0xFF, 0xFF] => {
            vehicle.faults.clear();
            Ok(Vec::new())
        }
        [0x14, code @ ..] if code.len() == 3 => {
            let dtc = find_dtc(code).ok_or(nrc::REQUEST_OUT_OF_RANGE)?;
            vehicle.faults.remove(&dtc);
            Ok(Vec::new())
        }
        [0x19, 0x02, mask] => {
            let mut out = vec![0x02, SUPPORTED_STATUS_BITS];
            for (dtc, record) in &vehicle.faults {
                if status(record) & mask != 0 {
                    out.extend(uds_code(*dtc));
                    out.push(status(record));
                }
            }
            Ok(out)
        }
        [0x19, sub @ (0x04 | 0x06), code @ .., record_number] if code.len() == 3 => {
            let dtc = find_dtc(code).ok_or(nrc::REQUEST_OUT_OF_RANGE)?;
            let mut out = vec![*sub];
            out.extend(code);
            let Some(record) = vehicle.faults.get(&dtc) else {
                out.push(0x00);
                return Ok(out);
            };
            out.push(status(record));
            if matches!(record_number, &LAST_OCCURRENCE | &ALL_RECORDS) {
                out.push(LAST_OCCURRENCE);
                if *sub == 0x04 {
                    out.extend(snapshot(record));
                } else {
                    out.extend(record.occurrences.to_be_bytes());
                }
            }
            Ok(out)
        }
        // The adapter also lists the user-defined memory, which is always empty.
        [0x19, 0x17, _, memory] => Ok(vec![0x17, *memory, SUPPORTED_STATUS_BITS]),
        [0x19, sub, ..] if !matches!(sub, 0x02 | 0x04 | 0x06 | 0x17) => {
            Err(nrc::SUB_FUNCTION_NOT_SUPPORTED)
        }
        [0x10 | 0x14 | 0x19 | 0x22 | 0x3E, ..] => Err(nrc::INCORRECT_LENGTH),
        _ => Err(nrc::SERVICE_NOT_SUPPORTED),
    }
}

const SUPPORTED_STATUS_BITS: u8 = 0x2B;
const LAST_OCCURRENCE: u8 = 0x20;
const ALL_RECORDS: u8 = 0xFF;

fn read_did(vehicle: &Vehicle, session: u8, did: u16) -> Option<Vec<u8>> {
    match did {
        0xF100 => Some(VARIANT.to_vec()),
        0xF186 => Some(vec![session]),
        0xF190 => Some(VIN.as_bytes().to_vec()),
        0xF200 => {
            let watts = (FAN_POWER_W * vehicle.fan_duty_pct / 100.0).round() as i32;
            Some(watts.to_be_bytes().to_vec())
        }
        _ => None,
    }
}

/// Trouble codes from the FLXC1000 description.
fn uds_code(dtc: Dtc) -> [u8; 3] {
    match dtc {
        Dtc::CoolantOverTemperature => [0x01, 0xE2, 0x40],
        Dtc::CoolantSensorHigh => [0x01, 0xE2, 0x42],
        Dtc::SystemVoltageLow => [0x01, 0xE2, 0x43],
    }
}

fn find_dtc(code: &[u8]) -> Option<Dtc> {
    [
        Dtc::CoolantOverTemperature,
        Dtc::CoolantSensorHigh,
        Dtc::SystemVoltageLow,
    ]
    .into_iter()
    .find(|dtc| uds_code(*dtc) == code)
}

/// Status bits: test failed, failed this cycle, confirmed, failed since clear.
fn status(record: &FaultRecord) -> u8 {
    if record.active { 0x2B } else { 0x2A }
}

/// DID, name and offset of the freeze frame values. They are sent in tenths,
/// and the offset keeps temperatures positive.
const SNAPSHOT: [(u16, &str, f64); 5] = [
    (0x0101, "engine_rpm", 0.0),
    (0x0102, "vehicle_speed", 0.0),
    (0x0103, "coolant_temperature", 40.0),
    (0x0104, "fan_duty", 0.0),
    (0x0105, "battery_voltage", 0.0),
];

/// Encodes the freeze frame as a count, then a DID and 32-bit value per entry.
fn snapshot(record: &FaultRecord) -> Vec<u8> {
    let mut out = vec![SNAPSHOT.len() as u8];
    for (did, name, offset) in SNAPSHOT {
        let value = record.freeze_frame[name].as_f64().unwrap_or_default();
        out.extend(did.to_be_bytes());
        out.extend((((value + offset) * 10.0).round() as u32).to_be_bytes());
    }
    out
}

/// Name and value of a raw freeze frame entry. The diagnostic description of
/// the ECU does not define these DIDs, so a client has to know them.
pub fn decode_snapshot(did: u64, raw: u64) -> Option<(&'static str, f64)> {
    let (_, name, offset) = SNAPSHOT.iter().find(|(d, ..)| u64::from(*d) == did)?;
    Some((name, round1(raw as f64 / 10.0 - offset)))
}

/// What a trouble code of the ECU, such as `01E240`, stands for.
pub fn meaning(code: &str) -> Option<String> {
    let raw = u32::from_str_radix(code, 16).ok()?.to_be_bytes();
    let (native_code, name) = describe(find_dtc(&raw[1..])?);
    Some(format!("Stands for {native_code}: {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overheated() -> Vehicle {
        let mut vehicle = Vehicle::default();
        vehicle.defects.fan_stuck = true;
        while vehicle.faults.is_empty() {
            vehicle.step(0.1);
        }
        vehicle
    }

    fn ask(vehicle: &mut Vehicle, request: &[u8]) -> Vec<u8> {
        handle_uds(vehicle, &mut { DEFAULT_SESSION }, request).expect("a response")
    }

    #[test]
    fn reads_identification_and_live_data() {
        let mut v = Vehicle::default();
        assert_eq!(
            ask(&mut v, &[0x22, 0xF1, 0x00]),
            [0x62, 0xF1, 0x00, 0x00, 0x01, 0x01]
        );
        assert_eq!(&ask(&mut v, &[0x22, 0xF1, 0x90])[3..], VIN.as_bytes());
        v.fan_duty_pct = 50.0;
        assert_eq!(
            ask(&mut v, &[0x22, 0xF2, 0x00]),
            [0x62, 0xF2, 0x00, 0, 0, 0, 200]
        );
    }

    #[test]
    fn reports_and_clears_faults() {
        let mut v = overheated();
        let list = ask(&mut v, &[0x19, 0x02, 0xFF]);
        assert_eq!(list, [0x59, 0x02, 0x2B, 0x01, 0xE2, 0x40, 0x2B]);

        let detail = ask(&mut v, &[0x19, 0x04, 0x01, 0xE2, 0x40, 0xFF]);
        assert_eq!(detail[..8], [0x59, 0x04, 0x01, 0xE2, 0x40, 0x2B, 0x20, 5]);
        assert_eq!(detail.len(), 8 + 5 * 6);
        let raw = u32::from_be_bytes(detail[22..26].try_into().unwrap());
        let (name, value) = decode_snapshot(0x0103, raw.into()).unwrap();
        assert_eq!(name, "coolant_temperature");
        assert_eq!(
            value,
            v.faults[&Dtc::CoolantOverTemperature].freeze_frame[name]
        );
        assert_eq!(
            meaning("01E240").unwrap(),
            "Stands for P0217: Engine coolant over temperature"
        );

        let user_memory = ask(&mut v, &[0x19, 0x17, 0xFF, 0x00]);
        assert_eq!(user_memory, [0x59, 0x17, 0x00, 0x2B]);

        assert_eq!(ask(&mut v, &[0x14, 0xFF, 0xFF, 0xFF]), [0x54]);
        assert_eq!(ask(&mut v, &[0x19, 0x02, 0xFF]).len(), 3);
        v.step(0.1);
        assert!(!v.faults.is_empty(), "a present defect is detected again");
    }

    #[test]
    fn rejects_bad_requests_and_honours_suppression() {
        let mut v = Vehicle::default();
        assert_eq!(ask(&mut v, &[0x22, 0x12, 0x34]), [0x7F, 0x22, 0x31]);
        assert_eq!(ask(&mut v, &[0x22]), [0x7F, 0x22, 0x13]);
        assert_eq!(ask(&mut v, &[0x19, 0x55]), [0x7F, 0x19, 0x12]);
        assert_eq!(ask(&mut v, &[0x2E, 0xF1, 0x90]), [0x7F, 0x2E, 0x11]);
        assert_eq!(ask(&mut v, &[0x3E, 0x00]), [0x7E, 0x00]);
        assert_eq!(handle_uds(&mut v, &mut 1, &[0x3E, 0x80]), None);
        assert_eq!(handle_uds(&mut v, &mut 1, &[]), None);
    }

    #[test]
    fn requires_routing_activation_and_a_known_target() {
        let vehicle = SharedVehicle::default();
        let (mut session, mut activated) = (DEFAULT_SESSION, false);
        let mut send = |kind, payload: &[u8]| {
            handle_doip(&vehicle, &mut session, &mut activated, kind, payload)
        };
        let request = [0x0E, 0x00, 0x10, 0x00, 0x3E, 0x00];
        assert!(send(DIAGNOSTIC_MESSAGE, &request).is_empty());
        let activation = send(ROUTING_ACTIVATION_REQUEST, &[0x0E, 0x00, 0x00, 0, 0, 0, 0]);
        assert_eq!(activation[0][8..13], [0x0E, 0x00, 0x10, 0x00, 0x10]);
        let replies = send(DIAGNOSTIC_MESSAGE, &request);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1][8..], [0x10, 0x00, 0x0E, 0x00, 0x7E, 0x00]);
        let refused = send(DIAGNOSTIC_MESSAGE, &[0x0E, 0x00, 0x20, 0x00, 0x3E, 0x00]);
        assert_eq!(refused[0][2..4], DIAGNOSTIC_NACK.to_be_bytes());
    }
}
