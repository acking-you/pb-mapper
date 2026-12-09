//! The accessibility service's way into computer use's bridge
//! (`pb_mapper_computer_android`), as the static natives of
//! `ComputerNative`. Pull-only like `desktop_jni`: the service's worker asks
//! for each call and answers it, so there is no `JNI_OnLoad`, no cached
//! `JavaVM` and no Android context, and Rust never calls into Java. A JNI
//! failure or a panic clears its pending exception and answers as if nothing
//! happened (no session, a detached session, a reply not taken), so Kotlin
//! never sees a throw.
use crate::desktop_video::guard;
use jni::{
    JNIEnv,
    objects::{JByteArray, JClass, JString},
    sys::{JNI_FALSE, JNI_TRUE, jboolean, jint, jlong, jstring},
};
use pb_mapper_computer_android::{self as computer, Answer, DETACHED, MAX_REPLY, Pulled};
use std::time::Duration;

/// The longest one `next` waits, so a worker sees often enough whether it
/// should still run.
const MAX_WAIT_MS: u32 = 30_000;

/// A reply larger than the bridge takes, answered without copying it.
const OVERSIZED: &str =
    r#"{"error":{"kind":"failed","message":"the accessibility service's reply is too large"}}"#;

fn clear(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(true) {
        let _ = env.exception_clear();
    }
}

/// Attach the service's session, replacing any earlier one: its number, or
/// 0 when none could be made.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_ComputerNative_attach(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    guard(0, || {
        jlong::try_from(computer::shared().attach()).unwrap_or(0)
    })
}

/// The next call's JSON for `session`, waiting up to `timeout_ms`: null
/// when none came, `{"id":0,"op":"detached"}` when the session is no longer
/// attached, and its worker stops. The service's worker thread only.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_ComputerNative_next(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    timeout_ms: jint,
) -> jstring {
    let pulled = guard(None, || {
        let session = u64::try_from(session).ok()?;
        let wait = u32::try_from(timeout_ms).ok()?.min(MAX_WAIT_MS);
        Some(computer::shared().next(session, Duration::from_millis(u64::from(wait))))
    });
    let text = match pulled {
        Some(Pulled::Call(call)) => call,
        Some(Pulled::Idle) => return std::ptr::null_mut(),
        Some(Pulled::Detached) | None => DETACHED.to_string(),
    };
    // A call whose string cannot be made is not lost for good: its caller
    // stops waiting at its deadline.
    match env.new_string(text) {
        Ok(text) => text.into_raw(),
        Err(_) => {
            clear(&mut env);
            std::ptr::null_mut()
        }
    }
}

/// Answer call `id` of `session` with an `Outcome`'s JSON and, for a
/// screenshot, the image's bytes (null for none). Whether the answer was
/// taken: false when the call is gone (it ran out of time, the session was
/// replaced).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_ComputerNative_reply(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    id: jlong,
    json: JString,
    binary: JByteArray,
) -> jboolean {
    let read = |env: &mut JNIEnv| -> jni::errors::Result<Option<(u64, u64, Answer)>> {
        let (Ok(session), Ok(id)) = (u64::try_from(session), u64::try_from(id)) else {
            return Ok(None);
        };
        if json.is_null() {
            return Ok(None);
        }
        let json = String::from(env.get_string(&json)?).into_bytes();
        let size = if binary.is_null() {
            0
        } else {
            usize::try_from(env.get_array_length(&binary)?).unwrap_or(usize::MAX)
        };
        let answer = if json.len().saturating_add(size) > MAX_REPLY {
            Answer {
                json: OVERSIZED.as_bytes().to_vec(),
                binary: Vec::new(),
            }
        } else if size == 0 {
            Answer {
                json,
                binary: Vec::new(),
            }
        } else {
            Answer {
                json,
                binary: env.convert_byte_array(&binary)?,
            }
        };
        Ok(Some((session, id, answer)))
    };
    let taken = guard(false, || match read(&mut env) {
        Ok(Some((session, id, answer))) => computer::shared().reply(session, id, answer),
        Ok(None) | Err(_) => false,
    });
    clear(&mut env);
    if taken { JNI_TRUE } else { JNI_FALSE }
}

/// Detach `session` if it is the attached one: what it pulled and what is
/// queued fail with the steps that turn the service on.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_ComputerNative_detach(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            computer::shared().detach(session);
        }
    });
}
