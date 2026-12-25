//! End-to-end tests over HTTP against the real OpenSOVD server.

mod common;

use common::{call, get, start, wait_for};
use serde_json::{Value, json};

fn ids(list: &Value) -> Vec<&str> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect()
}

#[test]
fn discovers_entities_and_live_data() {
    let base = start(None);
    let v1 = format!("{base}/sovd/v1");
    assert!(get(&format!("{base}/sovd/version-info"))["sovd_info"].is_array());

    let components = get(&format!("{v1}/components"));
    let mut names = ids(&components);
    names.sort_unstable();
    assert_eq!(names, ["engine", "power"]);
    assert_eq!(ids(&get(&format!("{v1}/apps"))), ["thermal_manager"]);

    let measured = get(&format!(
        "{v1}/components/engine/data?categories=currentData"
    ));
    assert_eq!(
        ids(&measured),
        ["engine_rpm", "vehicle_speed", "coolant_temperature"]
    );

    let url = format!("{v1}/components/engine/data/engine_rpm");
    let first = get(&url)["data"].clone();
    wait_for(&url, |b| b["data"] != first);
}

#[test]
fn writes_are_validated() {
    let v1 = format!("{}/sovd/v1", start(None));
    let limit = format!("{v1}/apps/thermal_manager/data/overheat_limit");
    assert_eq!(call("PUT", &limit, Some(json!({ "data": 120 }))).0, 204);
    assert_eq!(get(&limit)["data"], 120.0);

    assert_eq!(call("PUT", &limit, Some(json!({ "data": 500 }))).0, 400);
    assert_eq!(
        get(&limit)["data"],
        120.0,
        "a rejected write changes nothing"
    );

    let rpm = format!("{v1}/components/engine/data/engine_rpm");
    let (status, _) = call("PUT", &rpm, Some(json!({ "data": 1 })));
    assert!(
        (400..500).contains(&status),
        "read-only write gave {status}"
    );
    assert_eq!(
        call("GET", &format!("{v1}/components/engine/data/nope"), None).0,
        404
    );
}

#[test]
fn stuck_fan_raises_fault_with_freeze_frame_and_log() {
    let base = start(None);
    let engine = format!("{base}/sovd/v1/components/engine");
    let faults = format!("{engine}/faults");
    assert_eq!(get(&faults)["items"], json!([]));

    let defect = format!("{base}/bench/defects/fan_stuck");
    assert_eq!(call("PUT", &defect, Some(json!(true))).0, 204);
    let active = format!("{faults}?status[aggregatedStatus]=active");
    let list = wait_for(&active, |b| b["items"] != json!([]));
    assert_eq!(list["items"][0]["code"], "P0217");

    let detail = get(&format!("{faults}/P0217"));
    assert!(
        detail["environment_data"]["coolant_temperature"]
            .as_f64()
            .unwrap()
            >= 110.0
    );
    assert_eq!(detail["environment_data"]["fan_duty"], 0.0);

    let log = get(&format!("{engine}/logs/entries"));
    assert!(log.to_string().contains("P0217"), "{log}");

    // Repairing the fan keeps the fault in memory, but as passive.
    assert_eq!(call("PUT", &defect, Some(json!(false))).0, 204);
    wait_for(&active, |b| b["items"] == json!([]));
    assert_eq!(
        get(&faults)["items"][0]["status"]["aggregatedStatus"],
        "passive"
    );

    // Documents an upstream limit; the bench reset clears the memory instead.
    assert_eq!(call("DELETE", &faults, None).0, 501);
    assert_eq!(call("POST", &format!("{base}/bench/reset"), None).0, 204);
    assert_eq!(get(&faults)["items"], json!([]));
}

#[test]
fn faults_are_logged_on_their_own_component() {
    let base = start(None);
    let v1 = format!("{base}/sovd/v1/components");
    let defect = format!("{base}/bench/defects/alternator_failed");
    assert_eq!(call("PUT", &defect, Some(json!(true))).0, 204);
    let log = wait_for(&format!("{v1}/power/logs/entries"), |b| {
        b["items"] != json!([])
    });
    assert!(log.to_string().contains("P0562"), "{log}");
    assert_eq!(
        get(&format!("{v1}/engine/logs/entries"))["items"],
        json!([])
    );
}

#[test]
fn serves_dashboard() {
    let (status, body) = call("GET", &format!("{}/ui", start(None)), None);
    assert_eq!(status, 200);
    assert!(body.as_str().unwrap().contains("<title>"));
}
