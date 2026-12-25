//! Presents the legacy ECU as an ordinary SOVD component.
//!
//! Each request goes over HTTP to the OpenSOVD Classic Diagnostic Adapter,
//! which translates it to UDS over DoIP for the simulated ECU in [`crate::ecu`].

use std::time::Duration;

use async_trait::async_trait;
use opensovd_core::{
    Data, DataError, DataFilter, DataProvider, DataScope, Fault, FaultDetail, FaultError,
    FaultFilter, FaultProvider, Metadata,
};
use reqwest::{Client, StatusCode};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::{ecu, providers::matches};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Resource {
    id: &'static str,
    name: &'static str,
    category: &'static str,
    /// Resource and parameter names in the diagnostic description of the ECU.
    source: (&'static str, &'static str),
    schema: fn() -> Value,
}

const RESOURCES: [Resource; 2] = [
    Resource {
        id: "vin",
        name: "Vehicle Identification Number",
        category: "identData",
        source: ("VINDataIdentifier", "VIN"),
        schema: || json!({ "type": "string" }),
    },
    Resource {
        id: "fan_power",
        name: "Cooling Fan Power",
        category: "currentData",
        source: ("FluxCapacitorPowerConsumption", "PowerConsumption"),
        schema: || json!({ "type": "number", "x-unit": "W" }),
    },
];

enum AdapterError {
    NotFound,
    Failed(String),
}

impl From<reqwest::Error> for AdapterError {
    fn from(error: reqwest::Error) -> Self {
        Self::Failed(format!("diagnostic adapter is not reachable: {error}"))
    }
}

pub struct LegacyEcu {
    http: Client,
    api: String,
    token: Mutex<Option<String>>,
}

impl LegacyEcu {
    /// `adapter_url` is the root of the adapter, e.g. `http://127.0.0.1:20002`.
    pub fn new(adapter_url: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: Client::builder().no_proxy().timeout(TIMEOUT).build()?,
            api: format!("{}/sovd/v1", adapter_url.trim_end_matches('/')),
            token: Mutex::default(),
        })
    }

    async fn token(&self) -> Result<String, AdapterError> {
        let mut token = self.token.lock().await;
        if let Some(token) = &*token {
            return Ok(token.clone());
        }
        // The adapter's default security plugin is a development stub that
        // accepts any credentials.
        let reply: Value = self
            .http
            .post(format!("{}/authorize", self.api))
            .json(&json!({ "client_id": "sovd-prototype", "client_secret": "development" }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let new = reply["access_token"]
            .as_str()
            .ok_or_else(|| AdapterError::Failed("adapter sent no access token".into()))?;
        Ok(token.insert(new.to_owned()).clone())
    }

    /// Reads a resource of the ECU, given its path below the component.
    async fn get(&self, path: &str) -> Result<Value, AdapterError> {
        let result = self.request(path).await;
        // The server does not pass internal errors on to clients.
        if let Err(AdapterError::Failed(reason)) = &result {
            tracing::warn!(path, reason, "Request to the legacy ECU failed");
        }
        result
    }

    async fn request(&self, path: &str) -> Result<Value, AdapterError> {
        let url = format!("{}/components/flxc1000/{path}", self.api);
        for attempt in 0..2 {
            let request = self.http.get(&url).bearer_auth(self.token().await?);
            let response = request.send().await?;
            match response.status() {
                // The adapter may have restarted, so log in again once.
                StatusCode::UNAUTHORIZED if attempt == 0 => *self.token.lock().await = None,
                StatusCode::NOT_FOUND => return Err(AdapterError::NotFound),
                status if status.is_success() => return Ok(response.json().await?),
                status => {
                    let body = response.text().await.unwrap_or_default();
                    return Err(AdapterError::Failed(format!("adapter: {status} {body}")));
                }
            }
        }
        Err(AdapterError::Failed("adapter refused the login".into()))
    }
}

#[async_trait]
impl DataProvider for LegacyEcu {
    async fn data_list(&self, filter: DataFilter) -> Result<Vec<Metadata>, DataError> {
        let in_scope = |category: &str| match &filter.scope {
            Some(DataScope::Categories(c)) => c.iter().any(|x| x == category),
            Some(DataScope::Groups(_)) => false,
            None => true,
        };
        Ok(RESOURCES
            .iter()
            .filter(|r| in_scope(r.category) && filter.tags.is_empty())
            .map(|r| Metadata {
                id: r.id.into(),
                name: r.name.into(),
                category: r.category.into(),
                translation_id: None,
                groups: Vec::new(),
                tags: Vec::new(),
                schema: Some((r.schema)()),
                is_readable: true,
                is_writable: false,
            })
            .collect())
    }

    async fn data_read(&self, id: &str, include_schema: bool) -> Result<Data, DataError> {
        let resource = find(id)?;
        let (source, parameter) = resource.source;
        let mut reply = self
            .get(&format!("data/{source}"))
            .await
            .map_err(|e| match e {
                AdapterError::NotFound => DataError::NotFound(id.into()),
                AdapterError::Failed(message) => DataError::Internal(message),
            })?;
        Ok(Data {
            data: reply["data"][parameter].take(),
            schema: include_schema.then(resource.schema),
        })
    }

    async fn data_write(&self, id: &str, _value: Value) -> Result<(), DataError> {
        find(id)?;
        Err(DataError::ReadOnly)
    }
}

fn find(id: &str) -> Result<&'static Resource, DataError> {
    RESOURCES
        .iter()
        .find(|r| r.id == id)
        .ok_or_else(|| DataError::NotFound(id.into()))
}

/// Converts a fault of the adapter. `None` means that the ECU knows the code
/// but has not stored it: the adapter lists those too.
fn to_fault(item: &Value) -> Option<Fault> {
    let status = item["status"].as_object()?;
    if !["testFailed", "confirmedDTC"]
        .iter()
        .any(|bit| status.get(*bit) == Some(&Value::Bool(true)))
    {
        return None;
    }
    let active = status.get("testFailed") == Some(&Value::Bool(true));
    let code = item["code"].as_str()?;
    let mut status = status.clone();
    let aggregated = if active { "active" } else { "passive" };
    status.insert("aggregatedStatus".into(), aggregated.into());
    Some(Fault {
        code: code.into(),
        scope: item["scope"].as_str().map(Into::into),
        display_code: None,
        fault_name: item["fault_name"].as_str().unwrap_or(code).into(),
        fault_translation_id: None,
        severity: None,
        status: Some(status),
        symptom: ecu::meaning(code),
        symptom_translation_id: None,
        tags: Vec::new(),
    })
}

/// Collects the freeze frame values from all snapshot records.
fn freeze_frame(detail: &Value) -> Value {
    let records = detail["environment_data"]["snapshots"]["data"].as_object();
    let entries = records
        .into_iter()
        .flat_map(Map::values)
        .filter_map(|record| record["DTCSnapshotRecord"].as_array())
        .flatten()
        .filter_map(|entry| {
            let did = entry["DTCSnapshotRecordDid"].as_u64()?;
            let raw = entry["DTCSnapshotRecordDidData"].as_u64()?;
            let (name, value) = ecu::decode_snapshot(did, raw)?;
            Some((name.to_owned(), json!(value)))
        });
    Value::Object(entries.collect())
}

fn fault_error(error: AdapterError, code: &str) -> FaultError {
    match error {
        AdapterError::NotFound => FaultError::NotFound(code.into()),
        AdapterError::Failed(message) => FaultError::Internal(message),
    }
}

#[async_trait]
impl FaultProvider for LegacyEcu {
    async fn fault_list(&self, filter: FaultFilter) -> Result<Vec<Fault>, FaultError> {
        let reply = self
            .get("faults")
            .await
            .map_err(|e| fault_error(e, "faults"))?;
        let mut faults: Vec<_> = reply["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(to_fault)
            .filter(|fault| matches(fault, &filter))
            .collect();
        faults.sort_by(|a, b| a.code.cmp(&b.code));
        Ok(faults)
    }

    async fn fault_read(
        &self,
        code: &str,
        include_schema: bool,
    ) -> Result<FaultDetail, FaultError> {
        let not_found = || FaultError::NotFound(code.into());
        // Only known codes become part of the request path.
        ecu::meaning(code).ok_or_else(not_found)?;
        let detail = self
            .get(&format!("faults/{code}"))
            .await
            .map_err(|e| fault_error(e, code))?;
        Ok(FaultDetail {
            fault: to_fault(&detail["item"]).ok_or_else(not_found)?,
            environment_data: Some(freeze_frame(&detail)),
            errors: Vec::new(),
            schema: include_schema
                .then(|| json!({ "type": "object", "additionalProperties": { "type": "number" } })),
        })
    }
}
