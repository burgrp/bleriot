//! Process-lifetime transaction, latency, and packet counters per node.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

/// The request that started a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransactionOperation {
    /// GET → VALUE.
    Get = 0,
    /// SET → ACK.
    Set = 1,
}

impl TransactionOperation {
    /// Number of operations.
    pub const COUNT: usize = 2;
    /// All operations in index order.
    pub const ALL: [TransactionOperation; 2] =
        [TransactionOperation::Get, TransactionOperation::Set];

    /// Returns the metric path segment, `"get"` or `"set"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            TransactionOperation::Get => "get",
            TransactionOperation::Set => "set",
        }
    }
}

/// The single terminal result of a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransactionOutcome {
    /// Matched on the first attempt.
    SuccessFirst = 0,
    /// Matched on a retransmission.
    SuccessRetry = 1,
    /// Every attempt timed out.
    Timeout = 2,
    /// A send failed.
    SendError = 3,
    /// The caller canceled.
    Canceled = 4,
    /// The node's channel had no radio.
    NoRadio = 5,
}

impl TransactionOutcome {
    /// Number of outcomes.
    pub const COUNT: usize = 6;
    /// All outcomes in index order.
    pub const ALL: [TransactionOutcome; 6] = [
        TransactionOutcome::SuccessFirst,
        TransactionOutcome::SuccessRetry,
        TransactionOutcome::Timeout,
        TransactionOutcome::SendError,
        TransactionOutcome::Canceled,
        TransactionOutcome::NoRadio,
    ];

    /// Returns the metric path segment.
    pub const fn as_str(self) -> &'static str {
        match self {
            TransactionOutcome::SuccessFirst => "success_first",
            TransactionOutcome::SuccessRetry => "success_retry",
            TransactionOutcome::Timeout => "timeout",
            TransactionOutcome::SendError => "send_error",
            TransactionOutcome::Canceled => "canceled",
            TransactionOutcome::NoRadio => "no_radio",
        }
    }
}

/// Seven finite latency buckets and a cumulative `+Inf` bucket.
pub const LATENCY_BUCKET_COUNT: usize = 8;

const LATENCY_UPPER_BOUNDS: [Duration; LATENCY_BUCKET_COUNT - 1] = [
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Returns the upper bound of a latency bucket in seconds, `"+Inf"` for the
/// last bucket, or an empty string for an invalid index.
pub fn latency_bucket_label(index: usize) -> String {
    if index == LATENCY_BUCKET_COUNT - 1 {
        return "+Inf".into();
    }
    match LATENCY_UPPER_BOUNDS.get(index) {
        Some(bound) => format!("{}", bound.as_secs_f64()),
        None => String::new(),
    }
}

#[derive(Default)]
pub(crate) struct TransactionMetrics {
    pub(crate) outcomes: [AtomicU64; TransactionOutcome::COUNT],
    pub(crate) attempt_initial: AtomicU64,
    pub(crate) attempt_retry: AtomicU64,
    pub(crate) attempt_send_error: AtomicU64,
    pub(crate) attempt_timeout: AtomicU64,
    latency_count: AtomicU64,
    latency_sum_micros: AtomicU64,
}

#[derive(Default)]
pub(crate) struct PacketMetrics {
    pub(crate) rx_total: AtomicU64,
    pub(crate) rx_valid: AtomicU64,
    pub(crate) rx_matched_value: AtomicU64,
    pub(crate) rx_orphan_value: AtomicU64,
    pub(crate) rx_matched_ack: AtomicU64,
    pub(crate) rx_orphan_ack: AtomicU64,
    pub(crate) rx_null_value: AtomicU64,
    pub(crate) rx_invalid_decode: AtomicU64,
    pub(crate) rx_invalid_type: AtomicU64,
    pub(crate) rx_unknown_register: AtomicU64,
    pub(crate) tx_success: AtomicU64,
    pub(crate) tx_error: AtomicU64,
    pub(crate) last_received: AtomicI64,
    pub(crate) last_valid: AtomicI64,
}

#[derive(Default)]
pub(crate) struct NodeMetrics {
    pub(crate) transactions: [TransactionMetrics; TransactionOperation::COUNT],
    latency_count: AtomicU64,
    latency_sum_micros: AtomicU64,
    latency_buckets: [AtomicU64; LATENCY_BUCKET_COUNT],
    pub(crate) packet: PacketMetrics,
}

pub(crate) fn inc(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl NodeMetrics {
    pub(crate) fn transaction(&self, operation: TransactionOperation) -> &TransactionMetrics {
        &self.transactions[operation as usize]
    }

    pub(crate) fn record_outcome(
        &self,
        operation: TransactionOperation,
        outcome: TransactionOutcome,
    ) {
        inc(&self.transaction(operation).outcomes[outcome as usize]);
    }

    pub(crate) fn record_success_latency(
        &self,
        operation: TransactionOperation,
        elapsed: Duration,
    ) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let transaction = self.transaction(operation);
        inc(&transaction.latency_count);
        transaction
            .latency_sum_micros
            .fetch_add(micros, Ordering::Relaxed);
        inc(&self.latency_count);
        self.latency_sum_micros.fetch_add(micros, Ordering::Relaxed);
        for (index, upper) in LATENCY_UPPER_BOUNDS.iter().enumerate() {
            if elapsed <= *upper {
                inc(&self.latency_buckets[index]);
            }
        }
        inc(&self.latency_buckets[LATENCY_BUCKET_COUNT - 1]);
    }

    pub(crate) fn snapshot(&self) -> NodeStats {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let mut stats = NodeStats::default();
        for operation in TransactionOperation::ALL {
            let source = self.transaction(operation);
            let target = &mut stats.transactions[operation as usize];
            for outcome in TransactionOutcome::ALL {
                target.outcomes[outcome as usize] = load(&source.outcomes[outcome as usize]);
            }
            target.attempt_initial = load(&source.attempt_initial);
            target.attempt_retry = load(&source.attempt_retry);
            target.attempt_send_error = load(&source.attempt_send_error);
            target.attempt_timeout = load(&source.attempt_timeout);
            target.latency_count = load(&source.latency_count);
            target.latency_sum_micros = load(&source.latency_sum_micros);
        }
        stats.latency.count = load(&self.latency_count);
        stats.latency.sum_micros = load(&self.latency_sum_micros);
        for (index, bucket) in stats.latency.buckets.iter_mut().enumerate() {
            *bucket = load(&self.latency_buckets[index]);
        }
        let packet = &self.packet;
        stats.packet = PacketStats {
            rx_total: load(&packet.rx_total),
            rx_valid: load(&packet.rx_valid),
            rx_matched_value: load(&packet.rx_matched_value),
            rx_orphan_value: load(&packet.rx_orphan_value),
            rx_matched_ack: load(&packet.rx_matched_ack),
            rx_orphan_ack: load(&packet.rx_orphan_ack),
            rx_null_value: load(&packet.rx_null_value),
            rx_invalid_decode: load(&packet.rx_invalid_decode),
            rx_invalid_type: load(&packet.rx_invalid_type),
            rx_unknown_register: load(&packet.rx_unknown_register),
            tx_success: load(&packet.tx_success),
            tx_error: load(&packet.tx_error),
            last_received: packet.last_received.load(Ordering::Relaxed),
            last_valid: packet.last_valid.load(Ordering::Relaxed),
        };
        stats
    }
}

/// Cumulative transaction counters of one operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransactionStats {
    /// Terminal outcomes, indexed by [`TransactionOutcome`].
    pub outcomes: [u64; TransactionOutcome::COUNT],
    /// Initial sends attempted.
    pub attempt_initial: u64,
    /// Retransmissions attempted.
    pub attempt_retry: u64,
    /// Attempts whose send failed.
    pub attempt_send_error: u64,
    /// Attempts whose reply wait expired.
    pub attempt_timeout: u64,
    /// Successful transactions with a measured latency.
    pub latency_count: u64,
    /// Sum of successful transaction latencies in microseconds.
    pub latency_sum_micros: u64,
}

impl TransactionStats {
    /// Returns the count of one outcome.
    pub fn outcome(&self, outcome: TransactionOutcome) -> u64 {
        self.outcomes[outcome as usize]
    }
}

/// Cumulative histogram of successful transaction wall time, including the
/// time spent queued for the channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencyStats {
    /// Number of measured transactions.
    pub count: u64,
    /// Sum of latencies in microseconds.
    pub sum_micros: u64,
    /// Cumulative bucket counts; see [`latency_bucket_label`].
    pub buckets: [u64; LATENCY_BUCKET_COUNT],
}

/// Reception, validation, response class, and send counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketStats {
    /// Packets from this node's source address.
    pub rx_total: u64,
    /// Packets that decoded to a response type.
    pub rx_valid: u64,
    /// VALUE responses that completed a GET.
    pub rx_matched_value: u64,
    /// VALUE responses that matched no active GET.
    pub rx_orphan_value: u64,
    /// ACK responses that completed a SET.
    pub rx_matched_ack: u64,
    /// ACK responses that matched no active SET.
    pub rx_orphan_ack: u64,
    /// VALUE responses with NULL.
    pub rx_null_value: u64,
    /// Packets that failed to decode.
    pub rx_invalid_decode: u64,
    /// Packets with a type other than VALUE or ACK.
    pub rx_invalid_type: u64,
    /// Valid responses for a register missing from the descriptor.
    pub rx_unknown_register: u64,
    /// Successful sends.
    pub tx_success: u64,
    /// Failed sends.
    pub tx_error: u64,
    /// Unix time in seconds of the last received packet, or 0.
    pub last_received: i64,
    /// Unix time in seconds of the last valid response, or 0.
    pub last_valid: i64,
}

/// Point-in-time snapshot of a node's diagnostic counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeStats {
    /// Transaction counters indexed by [`TransactionOperation`].
    pub transactions: [TransactionStats; TransactionOperation::COUNT],
    /// Latency histogram of all operations.
    pub latency: LatencyStats,
    /// Packet counters.
    pub packet: PacketStats,
}

impl NodeStats {
    /// Returns the counters of one operation.
    pub fn transaction(&self, operation: TransactionOperation) -> &TransactionStats {
        &self.transactions[operation as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_labels() {
        let labels: Vec<String> = (0..LATENCY_BUCKET_COUNT)
            .map(latency_bucket_label)
            .collect();
        assert_eq!(
            labels,
            ["0.025", "0.05", "0.1", "0.2", "0.5", "1", "2", "+Inf"]
        );
        assert_eq!(latency_bucket_label(LATENCY_BUCKET_COUNT), "");
    }

    #[test]
    fn latency_buckets_are_cumulative() {
        let metrics = NodeMetrics::default();
        metrics.record_success_latency(TransactionOperation::Get, Duration::from_millis(60));
        let stats = metrics.snapshot();
        assert_eq!(stats.latency.buckets, [0, 0, 1, 1, 1, 1, 1, 1]);
        assert_eq!(stats.latency.sum_micros, 60_000);
        assert_eq!(
            stats.transaction(TransactionOperation::Get).latency_count,
            1
        );
    }
}
