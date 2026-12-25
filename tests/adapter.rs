//! End-to-end tests of the path SOVD -> Classic Diagnostic Adapter -> UDS over
//! DoIP -> simulated ECU. They share one test function because the ports are fixed.

mod common;

use std::{
    env,
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};

use common::{call, get, start, wait_for};
use serde_json::{Value, json};

const ADAPTER: &str = "http://127.0.0.1:20002";

struct Adapter(Child);

impl Adapter {
    fn start() -> Self {
        let dir = env::var("CDA_DIR").expect("CDA_DIR; use scripts/adapter.sh test");
        let config = concat!(env!("CARGO_MANIFEST_DIR"), "/cda/opensovd-cda.toml");
        let child = Command::new(format!("{dir}/opensovd-cda"))
            .args(["--config", config, "--databases-dir", "databases"])
            .current_dir(dir)
            .spawn()
            .expect("the adapter starts");
        Self(child)
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn is_empty(list: &Value) -> bool {
    list["items"] == json!([])
}

#[test]
#[ignore = "needs the Classic Diagnostic Adapter, run scripts/adapter.sh test"]
fn legacy_ecu_is_diagnosed_through_the_adapter() {
    let base = start(Some(ADAPTER));
    let v1 = format!("{base}/sovd/v1/components");
    let legacy = format!("{v1}/legacy_ecu");
    let power = format!("{legacy}/data/fan_power");

    // Without the adapter only the legacy ECU is unavailable.
    assert_eq!(call("GET", &power, None).0, 500);
    get(&format!("{v1}/engine/data/engine_rpm"));

    let adapter = Adapter::start();
    let deadline = Instant::now() + Duration::from_secs(20);
    while call("GET", &power, None).0 != 200 {
        assert!(Instant::now() < deadline, "the ECU was not found");
        sleep(Duration::from_millis(100));
    }
    assert_eq!(
        get(&format!("{legacy}/data/vin"))["data"],
        "SIMULATED00000001"
    );
    wait_for(&power, |b| b["data"].as_f64().unwrap() > 0.0);
    assert!(is_empty(&get(&format!("{legacy}/faults"))));

    // One defect is visible on both paths, with the same freeze frame.
    let defect = format!("{base}/bench/defects/fan_stuck");
    assert_eq!(call("PUT", &defect, Some(json!(true))).0, 204);
    let active = format!("{legacy}/faults?status[aggregatedStatus]=active");
    let list = wait_for(&active, |b| !is_empty(b));
    assert_eq!(list["items"][0]["code"], "01E240");
    assert_eq!(get(&power)["data"], 0);
    let via_uds = get(&format!("{legacy}/faults/01E240"));
    let native = get(&format!("{v1}/engine/faults/P0217"));
    assert_eq!(via_uds["environment_data"], native["environment_data"]);

    // Unlike the native server, the adapter can clear faults, given a lock.
    assert_eq!(call("PUT", &defect, Some(json!(false))).0, 204);
    wait_for(&active, is_empty);
    assert!(
        !is_empty(&get(&format!("{legacy}/faults"))),
        "stored as passive"
    );
    clear_faults_through_adapter();
    assert!(is_empty(&get(&format!("{legacy}/faults"))));
    assert!(is_empty(&get(&format!("{v1}/engine/faults"))));

    assert_eq!(
        call("GET", &format!("{legacy}/faults/..%2Fdata"), None).0,
        404
    );
    drop(adapter);
    assert_eq!(call("GET", &power, None).0, 500);
}

fn clear_faults_through_adapter() {
    let http: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
    let ecu = format!("{ADAPTER}/sovd/v1/components/flxc1000");
    let login: Value = http
        .post(format!("{ADAPTER}/sovd/v1/authorize"))
        .send_json(json!({ "client_id": "test", "client_secret": "test" }))
        .and_then(|mut r| r.body_mut().read_json())
        .unwrap();
    let auth = format!("Bearer {}", login["access_token"].as_str().unwrap());
    let lock: Value = http
        .post(format!("{ecu}/locks"))
        .header("authorization", &auth)
        .send_json(json!({ "lock_expiration": 30 }))
        .and_then(|mut r| r.body_mut().read_json())
        .unwrap();
    let cleared = http
        .delete(format!("{ecu}/faults"))
        .header("authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(cleared.status(), 204);
    // The adapter refuses other clients while the ECU is locked.
    http.delete(format!("{ecu}/locks/{}", lock["id"].as_str().unwrap()))
        .header("authorization", &auth)
        .call()
        .unwrap();
}
