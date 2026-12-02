//! The system around the host: timers, displays, consent, pointerless capture, keys and desktop checks.
use super::*;

/// Thread C's waits end on time where the kernel coalesces the process's
/// timers: on a CI runner a 2 ms condition-variable wait ended 8 ms late,
/// while this waiter's critical timer ends within about 1 ms.
#[test]
fn a_2ms_wait_is_not_coalesced() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut late: Vec<Duration> = (0..21)
        .map(|_| {
            let deadline = Instant::now() + Duration::from_millis(2);
            while Instant::now() < deadline {
                waiter.wait(deadline).unwrap();
            }
            Instant::now().saturating_duration_since(deadline)
        })
        .collect();
    late.sort_unstable();
    let median = late[late.len() / 2];
    assert!(median < Duration::from_millis(2), "{late:?}");
}

/// A test process's main thread waits on the tests and runs no main queue,
/// as a command-line host's may not: the layout read asked of it waits at
/// most `FIRST_READ`, a second ask waits not at all, and named keys keep
/// their ANSI places (the runner's US layout has them there too). Never a
/// hang, never a panic.
#[test]
fn the_layout_read_never_waits_on_an_absent_main_loop() {
    let started = Instant::now();
    layout::request(layout::FIRST_READ);
    layout::request(layout::FIRST_READ);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(layout::current().code(Key::A), 0x00);
}

/// Every active display is named by its UUID and measured in its current
/// mode's pixels, and its modes list. A runner without a display skips.
#[test]
fn displays_are_named_by_uuid_and_measured_in_pixels() {
    let displays = desktop::displays().unwrap();
    if displays.is_empty() {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "skipped {}: this Mac has no active display",
            module_path!()
        );
        return;
    }
    for display in displays {
        let lengths: Vec<usize> = display.name.split('-').map(str::len).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12], "{}", display.name);
        let mut modes = MacModes;
        let current = modes.current(&display.name).unwrap();
        assert_eq!(
            (current.width, current.height),
            (display.width, display.height),
            "{display:?}"
        );
        assert!(current.scale >= 1);
        modes.list(&display.name).unwrap();
    }
}

/// What a session's start waits on once it woke a display: an awake one
/// draws, found by its UUID or, without one, by its id, and another UUID
/// never matches it, or the wait would run out at every start; nor is it
/// taken for one that sleeps, which capture would fail. Every active
/// display is online, and the lid reads on a Mac without one. Nothing is
/// woken.
#[test]
fn a_woken_display_is_found_by_the_name_it_is_bound_by() {
    use crate::Display;
    use objc2_core_graphics::CGDisplayIsAsleep;
    let online = power::online();
    for display in desktop::displays().unwrap() {
        assert!(online.contains(&display.id), "{display:?}");
        if CGDisplayIsAsleep(display.id) {
            continue;
        }
        assert!(power::drawing(&display), "{display:?}");
        assert!(!power::sleeping(display.id), "{display:?}");
        let unnamed = Display {
            name: String::new(),
            ..display.clone()
        };
        assert!(power::drawing(&unnamed), "{display:?}");
        let other = Display {
            name: "00000000-0000-0000-0000-000000000000".into(),
            ..display
        };
        assert!(!power::drawing(&other), "{other:?}");
    }
    let _ = power::lid_closed();
}

/// Only a ScreenCaptureKit refusal or user stop ends capture consent.
#[test]
fn screen_capture_consent_is_classified_by_domain_and_code() {
    use super::super::capture::failure;
    use crate::{FailureKind, Permission};
    use objc2_foundation::{NSError, NSString};
    use objc2_screen_capture_kit::{SCStreamErrorCode, SCStreamErrorDomain};

    if !super::super::capture::available() {
        return;
    }
    let classify = |domain: &NSString, code: SCStreamErrorCode| {
        // SAFETY: the error has no userInfo dictionary.
        let err = unsafe { NSError::errorWithDomain_code_userInfo(domain, code.0, None) };
        failure(Some(&err))
    };
    // SAFETY: ScreenCaptureKit is available above.
    let domain = unsafe { SCStreamErrorDomain };
    assert_eq!(
        classify(domain, SCStreamErrorCode::UserDeclined).permission(),
        Some(Permission::ScreenCapture)
    );
    assert_eq!(
        classify(domain, SCStreamErrorCode::UserStopped).kind(),
        FailureKind::ConsentRevoked
    );
    assert_eq!(
        classify(
            &NSString::from_str("test.error"),
            SCStreamErrorCode::UserStopped
        )
        .kind(),
        FailureKind::CaptureFailed
    );
}

/// The stream leaves the pointer to the viewer and has the display fill the
/// frame where the system can stretch it (macOS 14), else fills what the
/// display does not cover with opaque black, as NV12 has no alpha. It stays
/// sRGB, as every viewer shows it, and SDR where the system offers HDR.
#[test]
fn capture_without_a_pointer_stays_opaque() {
    use objc2::ClassType;
    use objc2_core_graphics::{CGColor, kCGColorSpaceSRGB};
    use objc2_screen_capture_kit::{SCCaptureDynamicRange, SCStreamConfiguration};

    if !super::super::capture::available() {
        return;
    }
    let prepared = super::super::capture::configuration(Frame::exact(64, 64), true);
    let black = CGColor::new_srgb(0.0, 0.0, 0.0, 1.0);
    // SAFETY: the configuration is ours and holds its background for these
    // reads; the dynamic range is read only where its selector exists.
    unsafe {
        assert!(!prepared.config.showsCursor());
        let background = prepared.config.backgroundColor();
        assert!(CGColor::equal_to_color(Some(&background), Some(&black)));
        assert_eq!(
            prepared.config.colorSpaceName().to_string(),
            kCGColorSpaceSRGB.to_string()
        );
        if SCStreamConfiguration::class().responds_to(objc2::sel!(captureDynamicRange)) {
            assert_eq!(
                prepared.config.captureDynamicRange(),
                SCCaptureDynamicRange::SDR
            );
        }
        if SCStreamConfiguration::class().responds_to(objc2::sel!(preservesAspectRatio)) {
            assert!(!prepared.config.preservesAspectRatio());
        }
    }
}

/// Each key a viewer can press keeps, on its key-down, every Fn, keypad and
/// Help flag Core Graphics makes it with: an arrow's are what Mission
/// Control's Control-arrow looks for.
#[test]
fn key_downs_keep_the_flags_core_graphics_gives_them() {
    use super::super::keys::{FUNCTION, HELP, NUMERIC_PAD, kept_key_flags, usage_code};
    use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID};

    // A private state: each key's own flags, whatever this Mac holds down.
    let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
    for code in (0..=u16::MAX).filter_map(usage_code) {
        let event = CGEvent::new_keyboard_event(Some(&source), code, true).unwrap();
        let made = CGEvent::flags(Some(&event)).0 & (FUNCTION | HELP | NUMERIC_PAD);
        assert_eq!(made & !kept_key_flags(code, true), 0, "key {code:#x}");
    }
}

/// `MacDesktop` reads WindowServer for every check the injection boundary,
/// a display mode change and the context check make (`prepare`, `display`,
/// `display_matches`), and lets the checks around a capture or a pointer
/// read (`prepare_recent`, `display_matches_recent`) take one that passed
/// within `REUSE`; after a forget, as its own mode change makes, they read.
/// Needs no grant. A runner without a display skips; where the session
/// check fails (a locked screen), only its failure is checked, which is
/// read every time and never reused.
#[test]
fn only_capture_and_the_pointer_reuse_a_mac_desktop_check() {
    use crate::{DisplaySelection, platform::Desktop};

    let Ok(display) = desktop::resolve(&DisplaySelection::Primary) else {
        // Past the harness's capture, so that the log says so.
        let _ = writeln!(
            std::io::stderr(),
            "skipped {}: this Mac has no active display",
            module_path!()
        );
        return;
    };
    let mut mac = desktop::MacDesktop::open(&display).unwrap();
    let expected = mac.display().unwrap();
    let matches = |mac: &mut desktop::MacDesktop, recent: bool| {
        let matched = if recent {
            mac.display_matches_recent(&expected)
        } else {
            mac.display_matches(&expected)
        };
        assert!(matched.unwrap(), "the display changed during the test");
    };

    // The geometry: a fresh check reads every time, and renews what the
    // recent ones take.
    let fresh = reads_in(&mut mac, |mac| {
        matches(mac, false);
        matches(mac, false);
        mac.display().unwrap();
    });
    assert_eq!(fresh, (0, 3));
    let recent = reads_in(&mut mac, |mac| {
        mac.forget_recent();
        mac.display().unwrap();
        matches(mac, true);
        matches(mac, true);
    });
    assert_eq!(recent, (0, 1));
    let forgot = reads_in(&mut mac, |mac| {
        matches(mac, false);
        mac.forget_recent();
        matches(mac, true);
        matches(mac, true);
    });
    assert_eq!(forgot, (0, 2));

    // The session: the same, while it passes.
    if let Err(failure) = mac.prepare(|| {}) {
        let failing = reads_in(&mut mac, |mac| {
            for _ in 0..2 {
                let switched = Cell::new(false);
                assert!(mac.prepare_recent(|| switched.set(true)).is_err());
                assert!(switched.get(), "a failed check releases what is held");
            }
        });
        assert_eq!(failing, (2, 0));
        let _ = writeln!(
            std::io::stderr(),
            "{}: the session check fails here ({failure}): only its failure was checked",
            module_path!()
        );
        return;
    }
    let fresh = reads_in(&mut mac, |mac| {
        mac.prepare(|| {}).unwrap();
        mac.prepare(|| {}).unwrap();
    });
    assert_eq!(fresh, (2, 0));
    let recent = reads_in(&mut mac, |mac| {
        mac.forget_recent();
        mac.prepare(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
    });
    assert_eq!(recent, (1, 0));
    let forgot = reads_in(&mut mac, |mac| {
        mac.prepare(|| {}).unwrap();
        mac.forget_recent();
        mac.prepare_recent(|| {}).unwrap();
        mac.prepare_recent(|| {}).unwrap();
    });
    assert_eq!(forgot, (2, 0));
}
