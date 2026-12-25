# SOVD prototype

A simulated vehicle that is diagnosed over SOVD (ISO 17978-3). The HTTP API comes
from the real [Eclipse OpenSOVD](https://github.com/eclipse-opensovd/opensovd-core)
server library, pinned to a commit in `Cargo.toml`. The vehicle behind it is simulated.

![Dashboard with two injected defects](dashboard.png)

## Run

Requires Rust 1.100 or later.

```bash
cargo run
```

Open <http://127.0.0.1:7690/ui>. Inject "Cooling fan stuck" and wait: the coolant
heats up and fault P0217 appears with a freeze frame.

| Variable    | Default          | Meaning                                    |
|-------------|------------------|--------------------------------------------|
| `SOVD_ADDR` | `127.0.0.1:7690` | Listen address                             |
| `CDA_URL`   | not set          | Adapter address. Starts the legacy ECU     |
| `SIM_SPEED` | `1`              | Simulated seconds per real second (0–100)  |

## Try the API

```bash
curl http://127.0.0.1:7690/sovd/v1/components
```

```bash
curl http://127.0.0.1:7690/sovd/v1/components/engine/data/coolant_temperature
```

```bash
curl -X PUT -H 'content-type: application/json' -d '{"data":"on"}' http://127.0.0.1:7690/sovd/v1/apps/thermal_manager/data/fan_mode
```

```bash
curl -g 'http://127.0.0.1:7690/sovd/v1/components/engine/faults?status[aggregatedStatus]=active'
```

## Legacy ECU through the Classic Diagnostic Adapter

Vehicles contain many ECUs that speak only UDS. The OpenSOVD
[Classic Diagnostic Adapter](https://github.com/eclipse-opensovd/classic-diagnostic-adapter)
(CDA) makes them available over SOVD. This starts the prototype, a simulated UDS
ECU and the real adapter:

```bash
scripts/adapter.sh
```

The first run downloads and builds a pinned adapter version, which takes a few
minutes. The dashboard then shows a fourth component, "Legacy ECU":

```text
dashboard -> OpenSOVD server -> CDA -> UDS over DoIP -> simulated ECU
   7690      src/legacy.rs     20002       13400          src/ecu.rs
```

The ECU reports the same vehicle as the native components. Inject "Cooling fan
stuck", and the defect appears on both paths: as P0217, and as 01E240 over UDS.

The adapter needs a diagnostic description (MDD) of each ECU. Creating one takes the
ODX schema, which is not freely available, so the ECU follows `FLXC1000`, a fictional
ECU whose description ships with the adapter. Its names are borrowed:

| In the description                | In this prototype                      |
|-----------------------------------|----------------------------------------|
| `FluxCapacitorPowerConsumption`   | Cooling fan power                      |
| Trouble code 01E240               | P0217, engine coolant over temperature |
| Trouble code 01E242               | P0118, coolant sensor circuit high     |
| Trouble code 01E243               | P0562, system voltage low              |

The adapter can also be used directly. Its API is described at
<http://127.0.0.1:20002/swagger-ui>.

## Structure

| File               | Role                                                      |
|--------------------|-----------------------------------------------------------|
| `src/sim.rs`       | Vehicle model and fault detection, without any SOVD code  |
| `src/providers.rs` | Connects the model to the OpenSOVD provider traits        |
| `src/lib.rs`       | Entities, data resources and server set-up                |
| `src/bench.rs`     | Defect injection under `/bench`, which is not part of SOVD |
| `src/ecu.rs`       | Simulated legacy ECU: UDS over DoIP                       |
| `src/legacy.rs`    | Presents that ECU as a component, by way of the adapter   |
| `cda/`             | Adapter configuration                                     |
| `static/index.html`| Dashboard, built from what the server reports             |

To connect real hardware, replace the `read` and `write` functions in `src/lib.rs`
and the source of the fault records.

## Limits

- No authentication or TLS. Keep it on the local machine. OpenSOVD supports both.
- The pinned OpenSOVD version answers 501 to fault deletion and does not serve
  operations, locks or modes. The bench reset clears the fault memory instead.
- The adapter's default login accepts any credentials, and its trouble codes can be
  cleared by anyone who can reach it. By default, all
  servers listen on the loopback address only, but the adapter's discovery port
  (UDP 13400) is open on all network interfaces. Use it in a trusted network.
- The simulated ECU supports only the UDS services needed here (10, 14, 19, 22, 3E).

## Test

```bash
cargo test
```

The end-to-end test with the real adapter:

```bash
scripts/adapter.sh test
```

GitHub Actions runs both, the formatter and the linter on every pull request and on `main`.

## Licence

[Apache License 2.0](LICENSE). Dependencies keep their own licences.

This is an independent project. It is not affiliated with or endorsed by the
Eclipse Foundation. Eclipse is a registered trademark of the Eclipse Foundation.
