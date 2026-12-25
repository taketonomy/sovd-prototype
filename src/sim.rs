//! Simulated vehicle: a small thermal and electrical model with fault detection.
//!
//! This module knows nothing about SOVD. Time only advances through
//! [`Vehicle::step`], which keeps the model deterministic in tests.

use std::collections::BTreeMap;

use serde_json::{Value, json};

const AMBIENT_C: f64 = 25.0;
/// Reading of an NTC sensor with an open circuit.
const SENSOR_OPEN_C: f64 = -40.0;
const LOW_VOLTAGE_V: f64 = 11.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanMode {
    Auto,
    On,
    Off,
}

impl FanMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Hardware defects that the test bench can inject.
#[derive(Debug, Clone, Copy, Default)]
pub struct Defects {
    pub fan_stuck: bool,
    pub coolant_sensor_open: bool,
    pub alternator_failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Dtc {
    CoolantOverTemperature,
    CoolantSensorHigh,
    SystemVoltageLow,
}

#[derive(Debug, Clone)]
pub struct FaultRecord {
    pub active: bool,
    pub occurrences: u32,
    /// Vehicle state captured when the fault last became active.
    pub freeze_frame: Value,
}

#[derive(Debug, Clone, Copy)]
pub struct FaultChange {
    pub dtc: Dtc,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct Vehicle {
    time_s: f64,
    pub rpm: f64,
    pub speed_kmh: f64,
    /// True coolant temperature. Diagnostics see [`Vehicle::coolant_reading`].
    coolant_c: f64,
    pub fan_duty_pct: f64,
    pub battery_v: f64,
    pub charge_pct: f64,
    pub fan_mode: FanMode,
    pub overheat_limit_c: f64,
    pub defects: Defects,
    pub faults: BTreeMap<Dtc, FaultRecord>,
}

impl Default for Vehicle {
    fn default() -> Self {
        Self {
            time_s: 0.0,
            rpm: 2000.0,
            speed_kmh: 60.0,
            coolant_c: 90.0,
            fan_duty_pct: 0.0,
            battery_v: 14.1,
            charge_pct: 90.0,
            fan_mode: FanMode::Auto,
            overheat_limit_c: 110.0,
            defects: Defects::default(),
            faults: BTreeMap::new(),
        }
    }
}

impl Vehicle {
    /// Coolant temperature as the ECU measures it.
    pub fn coolant_reading(&self) -> f64 {
        if self.defects.coolant_sensor_open {
            SENSOR_OPEN_C
        } else {
            self.coolant_c
        }
    }

    /// Advances the model and returns the faults that changed state.
    pub fn step(&mut self, dt: f64) -> Vec<FaultChange> {
        self.time_s += dt;
        self.rpm = 2100.0 + 600.0 * (self.time_s / 9.0).sin();
        self.speed_kmh = self.rpm * 0.03;

        self.fan_duty_pct = self.fan_duty();
        let above_ambient = self.coolant_c - AMBIENT_C;
        let heating = 0.5 + self.rpm / 2600.0;
        let cooling = above_ambient * (0.01 + 0.013 * self.fan_duty_pct / 100.0);
        self.coolant_c += (heating - cooling) * dt;

        if self.defects.alternator_failed {
            self.charge_pct = (self.charge_pct - 1.5 * dt).max(0.0);
            self.battery_v = 11.0 + 1.7 * self.charge_pct / 100.0;
        } else {
            self.charge_pct = (self.charge_pct + 2.0 * dt).min(100.0);
            self.battery_v = 14.1;
        }

        self.detect_faults()
    }

    fn fan_duty(&self) -> f64 {
        if self.defects.fan_stuck {
            return 0.0;
        }
        match self.fan_mode {
            FanMode::On => 100.0,
            FanMode::Off => 0.0,
            // Without a plausible temperature, cool as much as possible.
            FanMode::Auto if self.defects.coolant_sensor_open => 100.0,
            FanMode::Auto => ((self.coolant_c - 88.0) * 10.0).clamp(0.0, 100.0),
        }
    }

    fn detect_faults(&mut self) -> Vec<FaultChange> {
        let reading = self.coolant_reading();
        // An active over-temperature fault recovers 5 degrees below the limit,
        // so that it does not flicker around the threshold.
        let overheated = self
            .faults
            .get(&Dtc::CoolantOverTemperature)
            .is_some_and(|f| f.active);
        let limit = self.overheat_limit_c - if overheated { 5.0 } else { 0.0 };

        let checks = [
            (Dtc::CoolantOverTemperature, reading > limit),
            (Dtc::CoolantSensorHigh, reading <= SENSOR_OPEN_C),
            (Dtc::SystemVoltageLow, self.battery_v < LOW_VOLTAGE_V),
        ];
        let mut changes = Vec::new();
        for (dtc, present) in checks {
            let was_active = self.faults.get(&dtc).is_some_and(|f| f.active);
            if present == was_active {
                continue;
            }
            if present {
                let freeze_frame = self.snapshot();
                let record = self.faults.entry(dtc).or_insert(FaultRecord {
                    active: false,
                    occurrences: 0,
                    freeze_frame: Value::Null,
                });
                record.active = true;
                record.occurrences += 1;
                record.freeze_frame = freeze_frame;
            } else if let Some(record) = self.faults.get_mut(&dtc) {
                record.active = false;
            }
            changes.push(FaultChange {
                dtc,
                active: present,
            });
        }
        changes
    }

    fn snapshot(&self) -> Value {
        json!({
            "engine_rpm": round1(self.rpm),
            "vehicle_speed": round1(self.speed_kmh),
            "coolant_temperature": round1(self.coolant_reading()),
            "fan_duty": round1(self.fan_duty_pct),
            "battery_voltage": round1(self.battery_v),
        })
    }
}

pub fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(vehicle: &mut Vehicle, seconds: u32) -> Vec<FaultChange> {
        (0..seconds * 10).flat_map(|_| vehicle.step(0.1)).collect()
    }

    #[test]
    fn healthy_vehicle_stays_fault_free() {
        let mut v = Vehicle::default();
        assert!(run(&mut v, 3600).is_empty());
        assert!((85.0..105.0).contains(&v.coolant_reading()));
    }

    #[test]
    fn stuck_fan_overheats_then_recovers_as_passive() {
        let mut v = Vehicle::default();
        v.defects.fan_stuck = true;
        let changes = run(&mut v, 120);
        assert_eq!(changes.len(), 1, "one activation, no flicker");
        let record = &v.faults[&Dtc::CoolantOverTemperature];
        assert!(record.active);
        assert_eq!(record.freeze_frame["fan_duty"], 0.0);

        v.defects.fan_stuck = false;
        assert_eq!(run(&mut v, 120).len(), 1);
        let record = &v.faults[&Dtc::CoolantOverTemperature];
        assert!(!record.active);
        assert_eq!(record.occurrences, 1);
    }

    #[test]
    fn open_sensor_forces_full_cooling() {
        let mut v = Vehicle::default();
        v.defects.coolant_sensor_open = true;
        run(&mut v, 1);
        assert!(v.faults[&Dtc::CoolantSensorHigh].active);
        assert_eq!(v.fan_duty_pct, 100.0);
    }

    #[test]
    fn failed_alternator_drains_battery() {
        let mut v = Vehicle::default();
        v.defects.alternator_failed = true;
        run(&mut v, 60);
        assert!(v.faults[&Dtc::SystemVoltageLow].active);
    }
}
