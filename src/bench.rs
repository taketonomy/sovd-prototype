//! Test bench API for injecting hardware defects. It is not part of SOVD.
//!
//! - `GET /bench/defects` lists the defects.
//! - `PUT /bench/defects/{name}` with `true` or `false` injects or repairs one.
//! - `POST /bench/reset` restores a new vehicle with an empty fault memory.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde_json::{Value, json};

use crate::{providers::SharedVehicle, sim::Vehicle};

pub fn router(vehicle: SharedVehicle) -> Router {
    Router::new()
        .route("/defects", get(list))
        .route("/defects/{name}", put(set))
        .route("/reset", post(reset))
        .with_state(vehicle)
}

async fn list(State(vehicle): State<SharedVehicle>) -> Json<Value> {
    let d = vehicle.lock().defects;
    Json(json!({
        "fan_stuck": d.fan_stuck,
        "coolant_sensor_open": d.coolant_sensor_open,
        "alternator_failed": d.alternator_failed,
    }))
}

async fn set(
    State(vehicle): State<SharedVehicle>,
    Path(name): Path<String>,
    Json(present): Json<bool>,
) -> StatusCode {
    let mut vehicle = vehicle.lock();
    let defect = match name.as_str() {
        "fan_stuck" => &mut vehicle.defects.fan_stuck,
        "coolant_sensor_open" => &mut vehicle.defects.coolant_sensor_open,
        "alternator_failed" => &mut vehicle.defects.alternator_failed,
        _ => return StatusCode::NOT_FOUND,
    };
    *defect = present;
    StatusCode::NO_CONTENT
}

async fn reset(State(vehicle): State<SharedVehicle>) -> StatusCode {
    *vehicle.lock() = Vehicle::default();
    StatusCode::NO_CONTENT
}
