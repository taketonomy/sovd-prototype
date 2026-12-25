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

## Structure

| File               | Role                                                      |
|--------------------|-----------------------------------------------------------|
| `src/sim.rs`       | Vehicle model and fault detection, without any SOVD code  |
| `src/providers.rs` | Connects the model to the OpenSOVD provider traits        |
| `src/lib.rs`       | Entities, data resources and server set-up                |
| `src/bench.rs`     | Defect injection under `/bench`, which is not part of SOVD |
| `static/index.html`| Dashboard, built from what the server reports             |

To connect real hardware, replace the `read` and `write` functions in `src/lib.rs`
and the source of the fault records.

## Limits

- No authentication or TLS. Keep it on the local machine. OpenSOVD supports both.
- The pinned OpenSOVD version answers 501 to fault deletion and does not serve
  operations, locks or modes. The bench reset clears the fault memory instead.
- No UDS or DoIP. Legacy ECUs need the OpenSOVD Classic Diagnostic Adapter.

## Test

```bash
cargo test
```

## Licence

[Apache License 2.0](LICENSE). Dependencies keep their own licences.

This is an independent project. It is not affiliated with or endorsed by the
Eclipse Foundation. Eclipse is a registered trademark of the Eclipse Foundation.
