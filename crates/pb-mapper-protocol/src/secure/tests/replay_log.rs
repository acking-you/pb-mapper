//! The replay log on disk: restarts, damage, layout, compaction and rollback.
use super::*;

/// A closed guard has logged what it admitted and touches the log no more,
/// though it still lives, as a stopped relay's does in a connection not yet
/// gone: it refuses what comes after, and the guard opened on the log next
/// has it alone.
#[test]
fn a_closed_replay_guard_leaves_the_log_to_the_next() {
    let scratch = TempPath::new("replay-closed");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    let (before, after) = ([21_u8; 32], [22_u8; 32]);
    let closed = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        closed.admit(KeyId::from_u64(7), &before, now).wait(),
        FirstFlightAdmit::Fresh
    );
    closed.close();
    assert_eq!(
        closed.admit(KeyId::from_u64(7), &after, now).wait(),
        FirstFlightAdmit::Unavailable
    );

    let next = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        next.admit(KeyId::from_u64(7), &before, now).wait(),
        FirstFlightAdmit::Replayed
    );
    assert_eq!(
        next.admit(KeyId::from_u64(7), &after, now).wait(),
        FirstFlightAdmit::Fresh
    );
    drop(closed);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        [replay_record(before, now), replay_record(after, now)].concat()
    );
}

/// A crash in the middle of an append leaves the log's last record cut off.
/// A relay that restarts on that log drops the cut-off record, whose
/// admission was never acknowledged, and keeps the records before it: what it
/// admitted is still refused as a replay, and it admits again, onto a log of
/// whole records.
#[test]
fn a_restart_drops_the_record_a_crash_cut_off() {
    let scratch = TempPath::new("replay-torn");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    let admitted = [17_u8; 32];
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(7), &admitted, now).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    // The next record's fingerprint and the first bytes of its time.
    let cut_off = [18_u8; 32];
    let mut log = std::fs::read(&path).unwrap();
    log.extend_from_slice(&replay_record(cut_off, now)[..36]);
    std::fs::write(&path, log).unwrap();

    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        restored.admit(KeyId::from_u64(7), &admitted, now).wait(),
        FirstFlightAdmit::Replayed
    );
    assert_eq!(
        restored.admit(KeyId::from_u64(7), &cut_off, now).wait(),
        FirstFlightAdmit::Fresh
    );
    drop(restored);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        [replay_record(admitted, now), replay_record(cut_off, now)].concat()
    );
}

/// Only a log's last record is ever cut off by a crash. A log in which a
/// record cut off is followed by others, or a file that is no replay log at
/// all, still fails closed: every protocol-v2 first flight is refused, and the
/// file is left as it is for the operator.
#[test]
fn a_damaged_replay_log_still_fails_closed() {
    let scratch = TempPath::new("replay-damaged");
    std::fs::create_dir(&scratch).unwrap();
    let now = unix_seconds();
    let damaged = [
        replay_record([1; 32], now),
        replay_record([2; 32], now)[..10].to_vec(),
        replay_record([3; 32], now),
    ]
    .concat();
    let not_a_log = b"pb-mapper state, but no first-flight replay log.\n".to_vec();
    for (name, contents) in [("damaged", damaged), ("not-a-log", not_a_log)] {
        let path = scratch.join(name);
        std::fs::write(&path, &contents).unwrap();
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(9), &[9; 32], now).wait(),
            FirstFlightAdmit::Unavailable,
            "{name}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), contents, "{name}");
    }
}

#[test]
fn replay_rewrite_succeeds_when_a_pid_temporary_file_already_exists() {
    let scratch = TempPath::new("replay-tmp");
    std::fs::create_dir(&scratch).unwrap();
    let path = scratch.join("connection.replay");
    let now = unix_seconds();
    let fingerprint = [19_u8; 32];
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(9), &fingerprint, now).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    let leftover = path.with_file_name(format!(".connection.replay.tmp-{}", std::process::id()));
    std::fs::write(&leftover, b"stale").unwrap();
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        restored.admit(KeyId::from_u64(9), &fingerprint, now).wait(),
        FirstFlightAdmit::Replayed
    );
}

/// What the replay log holds, which a relay reads back after an upgrade: per
/// admission, the SHA-256 fingerprint of key id and salt, then the admission
/// time big-endian.
#[test]
fn replay_log_records_keep_their_layout() {
    let fingerprint = replay_fingerprint(KeyId::from_u64(7), &[3; CONNECTION_SALT_LEN]);
    assert_eq!(
        hex(&fingerprint),
        "d771a0d52b7477ba0b9fa8e6d5319f353ba65029bdd6fffd5118ed0cebe80b1f"
    );
    let scratch = TempPath::new("replay-layout");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    let mut written = fingerprint.to_vec();
    written.extend_from_slice(&now.to_be_bytes());
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(7), &fingerprint, now).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), written);

    // A log written by hand, not by this code, reads back the same way.
    let other = [0xcd_u8; 32];
    let mut handmade = other.to_vec();
    handmade.extend_from_slice(&now.to_be_bytes());
    std::fs::write(&path, &handmade).unwrap();
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        restored.admit(KeyId::from_u64(8), &other, now).wait(),
        FirstFlightAdmit::Replayed
    );
    drop(restored);
}

#[test]
fn persisted_first_flights_survive_replay_guard_restart() {
    let scratch = TempPath::new("replay");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    let fingerprint = [13_u8; 32];
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(7), &fingerprint, now).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        restored.admit(KeyId::from_u64(7), &fingerprint, now).wait(),
        FirstFlightAdmit::Replayed
    );
}

#[test]
fn restored_replay_log_consumes_the_aggregate_budget() {
    let scratch = TempPath::new("replay-total");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS)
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
    }
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS)
        .with_max_per_key(100)
        .with_max_total(2);
    assert_eq!(
        restored.admit(KeyId::from_u64(3), &[3_u8; 32], now).wait(),
        FirstFlightAdmit::Limited
    );
}

#[test]
fn restored_replay_generation_ages_with_loaded_records() {
    let scratch = TempPath::new("replay-age");
    let path = scratch.to_path_buf();
    let start = unix_seconds().saturating_sub(DEFAULT_REPLAY_WINDOW_SECONDS / 2);
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS)
            .with_max_per_key(100)
            .with_max_total(2);
        assert_eq!(
            guard.admit(KeyId::from_u64(1), &[1_u8; 32], start).wait(),
            FirstFlightAdmit::Fresh
        );
        assert_eq!(
            guard.admit(KeyId::from_u64(2), &[2_u8; 32], start).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS)
        .with_max_per_key(100)
        .with_max_total(2);
    assert_eq!(
        restored
            .admit(
                KeyId::from_u64(3),
                &[3_u8; 32],
                start.saturating_add(DEFAULT_REPLAY_WINDOW_SECONDS)
            )
            .wait(),
        FirstFlightAdmit::Fresh
    );
}

// Compaction rewrites the log in place. On Windows that replace used to be
// refused while the compaction still held the log open, which latched the
// guard unavailable for every admission after the first minute.
#[test]
fn replay_log_accepts_admissions_after_compaction() {
    let scratch = TempPath::new("replay-compact");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    let later = now.saturating_add(REPLAY_COMPACT_INTERVAL_SECONDS);
    let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        guard.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(2), &[2_u8; 32], later).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        guard.admit(KeyId::from_u64(3), &[3_u8; 32], later).wait(),
        FirstFlightAdmit::Fresh
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        3 * REPLAY_RECORD_LEN as u64
    );
    drop(guard);
}

#[test]
fn replay_log_rollback_removes_a_partial_record() {
    use std::io::Write;

    let scratch = TempPath::new("replay-rollback");
    let path = scratch.to_path_buf();
    let now = unix_seconds();
    {
        let guard = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
        assert_eq!(
            guard.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
            FirstFlightAdmit::Fresh
        );
    }
    // An append that died partway through a record, as `persist` would leave it.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0xaa; 7])
        .unwrap();
    truncate_replay_log(&path, REPLAY_RECORD_LEN as u64).unwrap();
    let restored = ReplayGuard::open(Some(path.clone()), 1024, DEFAULT_REPLAY_WINDOW_SECONDS);
    assert_eq!(
        restored.admit(KeyId::from_u64(1), &[1_u8; 32], now).wait(),
        FirstFlightAdmit::Replayed
    );
    assert_eq!(
        restored.admit(KeyId::from_u64(2), &[2_u8; 32], now).wait(),
        FirstFlightAdmit::Fresh
    );
    drop(restored);
}
