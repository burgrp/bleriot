//! End-to-end transaction latency over the RF link between two USB radio
//! dongles (hub engine to node runtime), for each spreading factor.
//!
//! One operation is one full protocol transaction: the request, the node's
//! decode and device access, the reply, and the hub's decode. The time includes
//! USB transfers, air time, and the pacing of the emulated node.
//!
//! ```sh
//! BLERIOT_DONGLE_HUB=... BLERIOT_DONGLE_NODE=... \
//!     cargo bench -p bleriot-site --features dongles --bench dongles
//! ```
//!
//! `BLERIOT_BENCH_ITERATIONS` sets the operations per measurement (default 200).

#[path = "../tests/harness/mod.rs"]
mod harness;

use std::time::{Duration, Instant};

use bleriot_site::engine::metrics::TransactionOperation;
use harness::{Harness, NODE_ADDR, SPREAD_CONFIGS, TAG_SETTING, TAG_TEMP};
use tokio_util::sync::CancellationToken;

fn main() {
    let iterations: u32 = std::env::var("BLERIOT_BENCH_ITERATIONS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for operation in [TransactionOperation::Get, TransactionOperation::Set] {
            for sc in &SPREAD_CONFIGS {
                let Some(h) = Harness::setup(sc).await else {
                    return;
                };
                let elapsed = run(&h, operation, iterations).await;
                report(&h, operation, sc.name, iterations, elapsed);
                h.shutdown().await;
            }
        }
    });
}

async fn run(h: &Harness, operation: TransactionOperation, iterations: u32) -> Duration {
    let cancel = CancellationToken::new();
    h.device.seed(TAG_TEMP, 2137);
    let start = Instant::now();
    for i in 0..iterations {
        if operation == TransactionOperation::Get {
            let update = h
                .engine
                .get(&cancel, NODE_ADDR, TAG_TEMP)
                .await
                .expect("get");
            assert!(!update.null, "get returned null");
        } else {
            h.engine
                .set(&cancel, NODE_ADDR, TAG_SETTING, i as i32)
                .await
                .expect("set");
        }
    }
    start.elapsed()
}

fn report(
    h: &Harness,
    operation: TransactionOperation,
    spread: &str,
    iterations: u32,
    elapsed: Duration,
) {
    let stats = h.engine.snapshot_node(NODE_ADDR);
    let stats = stats.transaction(operation);
    let per_op = f64::from(iterations.max(1));
    println!(
        "{}/{spread}: {iterations} ops, {:.2} ms/op, {:.3} retries/op, {:.3} timeouts/op",
        operation.as_str(),
        elapsed.as_secs_f64() * 1e3 / per_op,
        stats.attempt_retry as f64 / per_op,
        stats.attempt_timeout as f64 / per_op,
    );
}
