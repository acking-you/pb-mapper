//! What ScreenCaptureKit can share, waited for: the shareable content, a
//! display and its filter, and a failure as the session reads it, a locked
//! screen included.
use super::*;

/// An immutable snapshot retained by the shareable-content callback and
/// read by the thread that requested it.
struct ShareableContent(Retained<SCShareableContent>);
// SAFETY: the retained snapshot is read-only on the receiving thread.
unsafe impl Send for ShareableContent {}

/// ScreenCaptureKit blocks capture while the Mac is locked, even when Screen
/// Recording is granted: report `SecureDesktop` rather than a fatal consent
/// revocation so the session stays connected for remote password unlock.
pub(crate) fn locked_screen() -> BackendError {
    BackendError::new(
        FailureKind::SecureDesktop,
        "macOS hides the lock screen; enter the password in the viewer to wake and unlock",
    )
}

pub(crate) fn blocked_by_lock_screen() -> bool {
    super::super::desktop::is_locked() && super::super::permissions::screen_capture_granted()
}

/// Non-streaming check of whether `ScreenCaptureKit` (`replayd`) currently
/// grants this process access to shareable display metadata. Called only after
/// the owner initiates Screen Recording setup or after a TCC change on an
/// already-granted process, never on cold unasked startup.
pub(crate) fn probe_access() -> bool {
    shareable(|handler| {
        // SAFETY: `handler` is valid for the duration of the completion callback.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                false, true, handler,
            );
        }
    })
    .is_ok()
}

/// A numeric error code identifies a ScreenCaptureKit failure only in its domain.
pub(crate) fn failure(error: Option<&NSError>) -> BackendError {
    let Some(error) = error else {
        if blocked_by_lock_screen() {
            return locked_screen();
        }
        return BackendError::new(
            FailureKind::CaptureFailed,
            "ScreenCaptureKit returned no error",
        );
    };
    let domain = error.domain();
    // SAFETY: the framework's static error domain, used only after its availability check.
    if domain.isEqualToString(unsafe { SCStreamErrorDomain }) {
        match SCStreamErrorCode(error.code()) {
            SCStreamErrorCode::UserStopped => {
                return BackendError::new(
                    FailureKind::ConsentRevoked,
                    format!(
                        "the owner stopped screen sharing: {}",
                        error.localizedDescription()
                    ),
                );
            }
            SCStreamErrorCode::UserDeclined if !blocked_by_lock_screen() => {
                return super::super::platform::screen_capture_missing();
            }
            _ => {}
        }
    }
    if blocked_by_lock_screen() {
        return locked_screen();
    }
    BackendError::new(
        FailureKind::CaptureFailed,
        format!(
            "ScreenCaptureKit failed ({domain}, {}): {}",
            error.code(),
            error.localizedDescription()
        ),
    )
}

/// Wait for one display, stream-start or screenshot completion.
pub(crate) fn answer<T>(receiver: mpsc::Receiver<Result<T>>, what: &str) -> Result<T> {
    receiver.recv_timeout(WAIT).map_err(|reason| {
        let detail = match reason {
            mpsc::RecvTimeoutError::Timeout => "timed out",
            mpsc::RecvTimeoutError::Disconnected => "ended without a result",
        };
        BackendError::new(
            FailureKind::CaptureFailed,
            format!("ScreenCaptureKit {what} {detail}"),
        )
    })?
}

/// What ScreenCaptureKit's shareable-content `request` gives, waited for.
/// `request` makes the call with the handler it is given.
pub(crate) fn shareable(
    request: impl FnOnce(&block2::DynBlock<dyn Fn(*mut SCShareableContent, *mut NSError)>),
) -> Result<Retained<SCShareableContent>> {
    // ScreenCaptureKit asserts the window server connection is up; a Core
    // Graphics call makes sure it is.
    CGMainDisplayID();
    let (sender, receiver) = mpsc::sync_channel(1);
    let handler = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: null or valid during the call.
        let content = unsafe { content.as_ref() }.map(|content| ShareableContent(content.retain()));
        // SAFETY: the callback owns the optional error for this call.
        let _ = sender.send(content.ok_or_else(|| failure(unsafe { err.as_ref() }).into()));
    });
    request(&handler);
    drop(handler);
    let ShareableContent(content) = answer(receiver, "display enumeration")?;
    Ok(content)
}

/// ScreenCaptureKit's display of id `id`, which a filter needs. Only the
/// on-screen windows are listed with it, without the desktop's: a filter of
/// a whole display excludes no window, so the picture is the same, and the
/// windows of every app off screen are not enumerated.
pub(crate) fn display(id: u32) -> Result<Retained<SCDisplay>> {
    let content = shareable(|handler| {
        // SAFETY: the handler outlives the call; ScreenCaptureKit copies it.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                true, true, handler,
            )
        }
    })?;
    // SAFETY: the content's displays, read on this thread.
    let displays = unsafe { content.displays() };
    displays
        .to_vec()
        .into_iter()
        // SAFETY: a display's id, read only.
        .find(|display| unsafe { display.displayID() } == id)
        .ok_or_else(|| {
            if blocked_by_lock_screen() {
                return locked_screen().into();
            }
            BackendError::new(
                FailureKind::DisplayLost,
                "ScreenCaptureKit does not list the selected display",
            )
            .into()
        })
}

/// A filter of all of `display`.
pub(crate) fn filter(display: &SCDisplay) -> Retained<SCContentFilter> {
    let none: Retained<NSArray<SCWindow>> = NSArray::new();
    // SAFETY: a display and an empty window list.
    unsafe {
        SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &none)
    }
}
