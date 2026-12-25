//! Adapters that expose the simulated vehicle through OpenSOVD provider traits.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use opensovd_core::{
    Data, DataError, DataFilter, DataProvider, DataScope, Fault, FaultDetail, FaultError,
    FaultFilter, FaultProvider, Metadata,
};
use serde_json::{Map, Value, json};

use crate::sim::{Dtc, FaultRecord, Vehicle};

/// The vehicle, shared by the simulation loop and all providers.
#[derive(Clone, Default)]
pub struct SharedVehicle(Arc<Mutex<Vehicle>>);

impl SharedVehicle {
    pub fn lock(&self) -> MutexGuard<'_, Vehicle> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type ReadFn = fn(&Vehicle) -> Value;
/// Validates and applies a value. The error is a message for the client.
type WriteFn = fn(&mut Vehicle, &Value) -> Result<(), String>;

/// One SOVD data resource.
pub struct Resource {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub schema: Value,
    pub read: ReadFn,
    pub write: Option<WriteFn>,
}

impl Resource {
    fn metadata(&self) -> Metadata {
        Metadata {
            id: self.id.into(),
            name: self.name.into(),
            category: self.category.into(),
            translation_id: None,
            groups: Vec::new(),
            tags: Vec::new(),
            schema: Some(self.schema.clone()),
            is_readable: true,
            is_writable: self.write.is_some(),
        }
    }
}

pub struct VehicleData {
    pub vehicle: SharedVehicle,
    pub resources: Vec<Resource>,
}

impl VehicleData {
    fn find(&self, id: &str) -> Result<&Resource, DataError> {
        self.resources
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| DataError::NotFound(id.into()))
    }
}

#[async_trait]
impl DataProvider for VehicleData {
    async fn data_list(&self, filter: DataFilter) -> Result<Vec<Metadata>, DataError> {
        Ok(self
            .resources
            .iter()
            .map(Resource::metadata)
            .filter(|m| match &filter.scope {
                Some(DataScope::Categories(c)) => c.contains(&m.category),
                Some(DataScope::Groups(g)) => m.groups.iter().any(|x| g.contains(x)),
                None => true,
            })
            .filter(|m| filter.tags.is_empty() || m.tags.iter().any(|t| filter.tags.contains(t)))
            .collect())
    }

    async fn data_read(&self, id: &str, include_schema: bool) -> Result<Data, DataError> {
        let resource = self.find(id)?;
        Ok(Data {
            data: (resource.read)(&self.vehicle.lock()),
            schema: include_schema.then(|| resource.schema.clone()),
        })
    }

    async fn data_write(&self, id: &str, value: Value) -> Result<(), DataError> {
        let write = self.find(id)?.write.ok_or(DataError::ReadOnly)?;
        write(&mut self.vehicle.lock(), &value).map_err(|message| DataError::InvalidValue {
            path: String::new(),
            message,
        })
    }
}

/// Exposes the subset of vehicle faults that belongs to one entity.
pub struct VehicleFaults {
    pub vehicle: SharedVehicle,
    pub dtcs: &'static [Dtc],
}

struct DtcInfo {
    code: &'static str,
    name: &'static str,
    symptom: &'static str,
    severity: u32,
}

fn info(dtc: Dtc) -> DtcInfo {
    match dtc {
        Dtc::CoolantOverTemperature => DtcInfo {
            code: "P0217",
            name: "Engine coolant over temperature",
            symptom: "Coolant temperature is above the configured limit",
            severity: 1,
        },
        Dtc::CoolantSensorHigh => DtcInfo {
            code: "P0118",
            name: "Engine coolant temperature sensor circuit high",
            symptom: "Sensor circuit is open; the reading is not plausible",
            severity: 2,
        },
        Dtc::SystemVoltageLow => DtcInfo {
            code: "P0562",
            name: "System voltage low",
            symptom: "Battery voltage is below 11.8 V",
            severity: 2,
        },
    }
}

pub fn describe(dtc: Dtc) -> (&'static str, &'static str) {
    let info = info(dtc);
    (info.code, info.name)
}

fn to_fault(dtc: Dtc, record: &FaultRecord) -> Fault {
    let info = info(dtc);
    let status = if record.active { "active" } else { "passive" };
    Fault {
        code: info.code.into(),
        scope: None,
        display_code: Some(info.code.into()),
        fault_name: info.name.into(),
        fault_translation_id: None,
        severity: Some(info.severity),
        status: Some(Map::from_iter([
            ("aggregatedStatus".into(), status.into()),
            ("occurrenceCounter".into(), record.occurrences.into()),
        ])),
        symptom: Some(info.symptom.into()),
        symptom_translation_id: None,
        tags: Vec::new(),
    }
}

pub fn matches(fault: &Fault, filter: &FaultFilter) -> bool {
    let status_matches = filter.status.is_empty()
        || filter.status.iter().any(|(key, expected)| {
            fault
                .status
                .as_ref()
                .and_then(|status| status.get(key))
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .is_some_and(|actual| actual == *expected)
        });
    status_matches
        && filter
            .severity
            .is_none_or(|max| fault.severity.is_some_and(|s| s <= max))
        && (filter.scope.is_none() || filter.scope == fault.scope)
        && (filter.tags.is_empty() || fault.tags.iter().any(|t| filter.tags.contains(t)))
}

#[async_trait]
impl FaultProvider for VehicleFaults {
    async fn fault_list(&self, filter: FaultFilter) -> Result<Vec<Fault>, FaultError> {
        let vehicle = self.vehicle.lock();
        Ok(self
            .dtcs
            .iter()
            .filter_map(|dtc| Some(to_fault(*dtc, vehicle.faults.get(dtc)?)))
            .filter(|fault| matches(fault, &filter))
            .collect())
    }

    async fn fault_read(
        &self,
        code: &str,
        include_schema: bool,
    ) -> Result<FaultDetail, FaultError> {
        let vehicle = self.vehicle.lock();
        let (dtc, record) = self
            .dtcs
            .iter()
            .filter(|dtc| info(**dtc).code == code)
            .find_map(|dtc| Some((*dtc, vehicle.faults.get(dtc)?)))
            .ok_or_else(|| FaultError::NotFound(code.into()))?;
        Ok(FaultDetail {
            fault: to_fault(dtc, record),
            environment_data: Some(record.freeze_frame.clone()),
            errors: Vec::new(),
            schema: include_schema
                .then(|| json!({ "type": "object", "additionalProperties": { "type": "number" } })),
        })
    }
}
