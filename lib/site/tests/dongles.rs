//! Hardware-in-the-loop functional tests of the whole protocol stack over two
//! USB radio dongles. Every test runs once per spreading factor.
//!
//! ```sh
//! BLERIOT_DONGLE_HUB=mcp2210:/dev/hidraw3 BLERIOT_DONGLE_NODE=mcp2210:/dev/hidraw4 \
//!     cargo test -p bleriot-site --features dongles --test dongles
//! ```
//!
//! Without the two variables, every test is skipped.

mod harness;

use bleriot_site::engine::Update;
use harness::{
    Harness, NODE_ADDR, SPREAD_CONFIGS, TAG_SETTING, TAG_TEMP, TAG_UNKNOWN, WAIT_TIMEOUT,
};
use tokio_util::sync::CancellationToken;

// Runs `test` once per spreading factor, each with a new harness on that
// factor's channel.
async fn for_each_spread<F: AsyncFn(&Harness, &CancellationToken)>(test: F) {
    for sc in &SPREAD_CONFIGS {
        let Some(harness) = Harness::setup(sc).await else {
            return;
        };
        let cancel = CancellationToken::new();
        let deadline = tokio::time::timeout(WAIT_TIMEOUT, test(&harness, &cancel)).await;
        harness.shutdown().await;
        deadline.unwrap_or_else(|_| panic!("{}: timed out after {WAIT_TIMEOUT:?}", sc.name));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn get() {
    for_each_spread(async |h: &Harness, cancel: &CancellationToken| {
        h.device.seed(TAG_TEMP, 2137);
        let update = h
            .engine
            .get(cancel, NODE_ADDR, TAG_TEMP)
            .await
            .expect("get");
        assert_eq!(
            update,
            Update {
                value: 2137,
                null: false
            }
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn get_unknown_is_null() {
    for_each_spread(async |h: &Harness, cancel: &CancellationToken| {
        let update = h
            .engine
            .get(cancel, NODE_ADDR, TAG_UNKNOWN)
            .await
            .expect("get");
        assert!(update.null, "get unknown tag = {update:?}, want null");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn set_then_get() {
    for_each_spread(async |h: &Harness, cancel: &CancellationToken| {
        h.engine
            .set(cancel, NODE_ADDR, TAG_SETTING, 555)
            .await
            .expect("set");
        let update = h
            .engine
            .get(cancel, NODE_ADDR, TAG_SETTING)
            .await
            .expect("get");
        assert_eq!(
            update,
            Update {
                value: 555,
                null: false
            }
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn set_null_clears() {
    for_each_spread(async |h: &Harness, cancel: &CancellationToken| {
        h.device.seed(TAG_SETTING, 12);
        h.engine
            .set_null(cancel, NODE_ADDR, TAG_SETTING)
            .await
            .expect("set null");
        let update = h
            .engine
            .get(cancel, NODE_ADDR, TAG_SETTING)
            .await
            .expect("get");
        assert!(update.null, "get after set null = {update:?}, want null");
    })
    .await;
}
