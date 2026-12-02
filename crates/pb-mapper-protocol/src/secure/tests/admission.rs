//! Admission: the rotating Bloom filter and the per-credential and aggregate limits.
use super::*;

#[test]
fn rotating_bloom_covers_current_and_previous_window() {
    let mut bloom = RotatingBloom::new(1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    let value = [7_u8; 32];
    let start = bloom.current_started_at;
    assert!(!bloom.contains(&value, start));
    bloom.insert(&value, start);
    assert!(bloom.contains(&value, start + DEFAULT_REPLAY_WINDOW_SECONDS));
    assert!(!bloom.contains(
        &value,
        start + DEFAULT_REPLAY_WINDOW_SECONDS.saturating_mul(2) + 1
    ));
}

#[test]
fn rotating_bloom_retains_fingerprints_for_the_clock_skew_window() {
    let mut bloom = RotatingBloom::new(1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    let value = [9_u8; 32];
    let start = bloom.current_started_at;
    bloom.insert(&value, start);
    assert!(bloom.contains(&value, start + 120));
    assert!(bloom.contains(&value, start + MAX_CONNECTION_CLOCK_SKEW_SECONDS));
}

#[test]
fn rotating_bloom_retains_a_max_future_timestamp_past_the_next_rotation() {
    let mut bloom = RotatingBloom::new(1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    let value = [11_u8; 32];
    let start = bloom.current_started_at;
    let insert_at = start + DEFAULT_REPLAY_WINDOW_SECONDS - 1;
    bloom.insert(&value, insert_at);
    assert!(bloom.contains(
        &value,
        insert_at + MAX_CONNECTION_CLOCK_SKEW_SECONDS.saturating_mul(2) - 1
    ));
}

#[test]
fn per_credential_admission_limit_does_not_consume_other_keys() {
    let now = unix_seconds();
    let guard = ReplayGuard::open(None, 1024, DEFAULT_REPLAY_WINDOW_SECONDS).with_max_per_key(2);
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[2_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[3_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[3_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(2), &[4_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
        FirstFlightAdmit::Replayed
    );
}

#[test]
fn aggregate_admission_limit_covers_all_keys() {
    let now = unix_seconds();
    let guard = ReplayGuard::open(None, 1024, DEFAULT_REPLAY_WINDOW_SECONDS)
        .with_max_per_key(100)
        .with_max_total(2);
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(2), &[2_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(3), &[3_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(3), &[3_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(4), &[4_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
}

#[test]
fn failure_log_limiter_has_a_hard_cardinality_bound() {
    let mut limiter = FailureLogLimiter::default();
    let peer = "127.0.0.1".parse().unwrap();
    for key_id in 0..10_000 {
        limiter.record(peer, KeyId::from_u64(key_id), "invalid", 1_000);
    }
    assert_eq!(limiter.entries.len(), limiter::MAX_TRACKED);
    assert!(limiter.overflow.is_some());
}
