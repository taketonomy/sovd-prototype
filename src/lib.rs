//! SOVD prototype: a simulated vehicle served by the Eclipse OpenSOVD server.

mod bench;
mod ecu;
mod legacy;
mod providers;
mod sim;

use std::{net::SocketAddr, time::Duration};

use axum::{Router, response::Html, routing::get};
use jiff::Timestamp;
use opensovd_core::{App, Area, Component, LogContext, LogEntry, LogSeverity, Topology};
use opensovd_mocks::InMemoryLogProvider;
use opensovd_server::Server;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

use legacy::LegacyEcu;
use providers::{Resource, SharedVehicle, VehicleData, VehicleFaults, describe};
use sim::{Dtc, FanMode, round1};

/// Loopback only. The adapter expects the ECU on its own discovery port.
const DOIP_ADDRESS: ([u8; 4], u16) = ([127, 0, 0, 1], 13400);
const TICK: Duration = Duration::from_millis(100);

fn number(unit: &str) -> Value {
    json!({ "type": "number", "x-unit": unit })
}

fn measurement(
    id: &'static str,
    name: &'static str,
    unit: &str,
    read: fn(&sim::Vehicle) -> Value,
) -> Resource {
    Resource {
        id,
        name,
        category: "currentData",
        schema: number(unit),
        read,
        write: None,
    }
}

fn engine_resources() -> Vec<Resource> {
    vec![
        Resource {
            id: "vin",
            name: "Vehicle Identification Number",
            category: "identData",
            schema: json!({ "type": "string" }),
            read: |_| json!(ecu::VIN),
            write: None,
        },
        measurement("engine_rpm", "Engine Speed", "rpm", |v| {
            json!(v.rpm.round())
        }),
        measurement("vehicle_speed", "Vehicle Speed", "km/h", |v| {
            json!(round1(v.speed_kmh))
        }),
        measurement("coolant_temperature", "Coolant Temperature", "°C", |v| {
            json!(round1(v.coolant_reading()))
        }),
    ]
}

fn power_resources() -> Vec<Resource> {
    vec![
        measurement("battery_voltage", "Battery Voltage", "V", |v| {
            json!((v.battery_v * 100.0).round() / 100.0)
        }),
        measurement("state_of_charge", "State of Charge", "%", |v| {
            json!(round1(v.charge_pct))
        }),
    ]
}

fn thermal_resources() -> Vec<Resource> {
    vec![
        measurement("fan_duty", "Cooling Fan Duty", "%", |v| {
            json!(round1(v.fan_duty_pct))
        }),
        Resource {
            id: "fan_mode",
            name: "Cooling Fan Mode",
            category: "storedData",
            schema: json!({ "type": "string", "enum": ["auto", "on", "off"] }),
            read: |v| json!(v.fan_mode.as_str()),
            write: Some(|v, value| {
                v.fan_mode = value
                    .as_str()
                    .and_then(FanMode::parse)
                    .ok_or("expected one of: auto, on, off")?;
                Ok(())
            }),
        },
        Resource {
            id: "overheat_limit",
            name: "Overheat Warning Limit",
            category: "storedData",
            schema: json!({ "type": "number", "minimum": 90, "maximum": 130, "x-unit": "°C" }),
            read: |v| json!(v.overheat_limit_c),
            write: Some(|v, value| {
                v.overheat_limit_c = value
                    .as_f64()
                    .filter(|limit| (90.0..=130.0).contains(limit))
                    .ok_or("expected a number from 90 to 130")?;
                Ok(())
            }),
        },
    ]
}

/// One log per component, so that each fault is logged where it occurs.
#[derive(Default)]
struct Logs {
    engine: InMemoryLogProvider,
    power: InMemoryLogProvider,
}

impl Logs {
    fn push(&self, change: sim::FaultChange) {
        let log = match change.dtc {
            Dtc::CoolantOverTemperature | Dtc::CoolantSensorHigh => &self.engine,
            Dtc::SystemVoltageLow => &self.power,
        };
        log.push(log_entry(change));
    }
}

async fn topology(
    vehicle: &SharedVehicle,
    logs: &Logs,
    adapter_url: Option<&str>,
) -> Result<Topology, reqwest::Error> {
    let data = |resources| VehicleData {
        vehicle: vehicle.clone(),
        resources,
    };
    let faults = |dtcs| VehicleFaults {
        vehicle: vehicle.clone(),
        dtcs,
    };

    let topology = Topology::new();
    {
        let mut t = topology.write().await;
        t.add_area(Area::new("powertrain", "Powertrain"));
        t.add_area(Area::new("body", "Body and Energy"));
        t.add_component(
            Component::new("engine", "Engine Control Unit")
                .with_area_id("powertrain")
                .with_data_provider(data(engine_resources()))
                .with_fault_provider(faults(&[
                    Dtc::CoolantOverTemperature,
                    Dtc::CoolantSensorHigh,
                ]))
                .with_log_provider(logs.engine.clone()),
        );
        t.add_component(
            Component::new("power", "Power Supply Unit")
                .with_area_id("body")
                .with_data_provider(data(power_resources()))
                .with_fault_provider(faults(&[Dtc::SystemVoltageLow]))
                .with_log_provider(logs.power.clone()),
        );
        t.add_app(
            App::new("thermal_manager", "Thermal Manager")
                .with_component_id("engine")
                .with_area_id("powertrain")
                .with_data_provider(data(thermal_resources())),
        );
        if let Some(url) = adapter_url {
            t.add_component(
                Component::new("legacy_ecu", "Legacy ECU (UDS via adapter)")
                    .with_area_id("powertrain")
                    .with_data_provider(LegacyEcu::new(url)?)
                    .with_fault_provider(LegacyEcu::new(url)?),
            );
        }
    }
    Ok(topology)
}

fn log_entry(change: sim::FaultChange) -> LogEntry {
    let (code, name) = describe(change.dtc);
    let (severity, state) = if change.active {
        (LogSeverity::Error, "active")
    } else {
        (LogSeverity::Info, "passive")
    };
    LogEntry {
        timestamp: Timestamp::now(),
        context: LogContext {
            context_type: "x-simulator".into(),
            attributes: Map::from_iter([("fault".into(), code.into())]),
        },
        severity,
        msg: format!("{code} {name}: {state}"),
        href: None,
    }
}

pub struct Options {
    /// Simulated seconds per real second.
    pub speed: f64,
    /// Root URL of a Classic Diagnostic Adapter. If set, the simulated legacy
    /// ECU is started for it and shown as a component.
    pub adapter_url: Option<String>,
}

/// Serves the prototype until the process is told to stop.
pub async fn serve(
    listener: TcpListener,
    options: Options,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let vehicle = SharedVehicle::default();
    let logs = Logs::default();

    let ui = Router::new().route(
        "/",
        get(|| async { Html(include_str!("../static/index.html")) }),
    );
    let server = Server::builder()
        .base_uri("/sovd")?
        .listener(listener)
        .topology(topology(&vehicle, &logs, options.adapter_url.as_deref()).await?)
        .service("/ui", ui)
        .service("/bench", bench::router(vehicle.clone()))
        .build()?;

    let simulation = async {
        let mut ticks = tokio::time::interval(TICK);
        loop {
            ticks.tick().await;
            // Fixed substeps keep the model stable at any speed.
            let mut remaining = TICK.as_secs_f64() * options.speed;
            while remaining > 0.0 {
                let dt = remaining.min(0.1);
                let changes = vehicle.lock().step(dt);
                changes.into_iter().for_each(|change| logs.push(change));
                remaining -= dt;
            }
        }
    };

    let legacy_ecu = async {
        if options.adapter_url.is_none() {
            return std::future::pending().await;
        }
        let tcp = TcpListener::bind(SocketAddr::from(DOIP_ADDRESS)).await?;
        ecu::serve(vehicle.clone(), tcp, DOIP_ADDRESS.into()).await
    };

    tokio::select! {
        result = server.serve() => Ok(result?),
        result = legacy_ecu => Ok(result?),
        () = simulation => Ok(()),
    }
}
