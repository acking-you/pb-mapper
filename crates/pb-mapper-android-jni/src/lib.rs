//! The app's Android services' way into `pb-mapper-android-bridge`, as the
//! static natives of `PhoneNative`: the accessibility service's two workers
//! (computer use's calls, a controller's input) and the screen-share
//! service's capture and encoder.
//!
//! Pull-only like the app's `desktop_jni`: a service's thread asks for its next piece
//! of work and reports back, so there is no `JNI_OnLoad`, no cached
//! `JavaVM` and no Android context, and Rust never calls into Java. A JNI
//! failure or a panic clears its pending exception and answers as if
//! nothing happened (no session, a detached session, a report not taken),
//! so Kotlin never sees a throw.
//!
//! What crosses is primitive where it is hot: a command or an input op is a
//! code with its numbers in a caller-owned array, and an encoded unit is
//! copied once, out of the codec's own buffer. Only what is rare is JSON or
//! a string: a service's description when it attaches, a call and its
//! answer, typed text, a failure's words.

use jni::{
    JNIEnv,
    objects::{JByteArray, JByteBuffer, JClass, JFloatArray, JLongArray, JString},
    sys::{JNI_FALSE, JNI_TRUE, jboolean, jfloat, jint, jlong, jstring},
};
use pb_mapper_android_bridge::{
    calls::{self, Answer, DETACHED, MAX_REPLY},
    capture::{
        CaptureError, CaptureErrorKind, CaptureInfo, Codec, Command, DisplayGeometry, MAX_UNIT,
        Opened,
    },
    input::{self, InputInfo, MAX_POINTS, Op},
    shared,
};
use std::time::Duration;

/// The longest one `next` waits, so a worker sees often enough whether it
/// should still run.
const MAX_WAIT_MS: u32 = 30_000;

/// A reply larger than the bridge takes, answered without copying it.
const OVERSIZED: &str =
    r#"{"error":{"kind":"failed","message":"the accessibility service's reply is too large"}}"#;

// What `inputNext` and `captureNext` return, with `PhoneNative`'s constants.
const IDLE: jint = 0;
const DETACHED_CODE: jint = -1;
/// The arrays a caller passed are too short for the op, which is lost.
const INVALID: jint = -2;

const INPUT_TOUCH: jint = 1;
const INPUT_GLOBAL: jint = 2;
const INPUT_KEY: jint = 3;
const INPUT_TEXT: jint = 4;
/// `inputNext` fills `meta[0..4]`: an op's three numbers, then the cut
/// count it was taken under, which `inputWanted` is asked with.
const INPUT_META: usize = 4;

const CAPTURE_OPEN: jint = 1;
const CAPTURE_CLOSE: jint = 2;
const CAPTURE_RATE: jint = 3;
const CAPTURE_PAUSE: jint = 4;
const CAPTURE_SUBMIT: jint = 5;
const CAPTURE_STILL: jint = 6;
/// `captureNext` fills `meta[0..8]`.
const CAPTURE_META: usize = 8;

// Why the service failed, as `captureOpenFailed` and `captureFailed` say
// it: a size the encoder does not take, the capture, and, for 0 and
// everything else, the encoder.
const FAILED_SIZE: jint = 1;
const FAILED_CAPTURE: jint = 2;

/// The text of the last `INPUT_TEXT` op, for the `inputText` that follows
/// it on the same worker thread.
static TYPED: parking_lot::Mutex<Option<(u64, String)>> = parking_lot::Mutex::new(None);

/// Runs a native's body; a panic becomes `fallback` instead of unwinding
/// into the JVM.
pub fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or(fallback)
}

/// Clears a pending Java exception, so the native answers without a throw.
pub fn clear(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(true) {
        let _ = env.exception_clear();
    }
}

fn wait(timeout_ms: jint) -> Duration {
    let millis = u32::try_from(timeout_ms).unwrap_or(0).min(MAX_WAIT_MS);
    Duration::from_millis(u64::from(millis))
}

/// A Java string as Rust's; none for null or one JNI will not read.
pub fn text(env: &mut JNIEnv, value: &JString) -> Option<String> {
    if value.is_null() {
        return None;
    }
    env.get_string(value).ok().map(String::from)
}

/// `value` as a Java string; null where JNI makes none.
pub fn java_string(env: &mut JNIEnv, value: &str) -> jstring {
    match env.new_string(value) {
        Ok(value) => value.into_raw(),
        Err(_) => {
            clear(env);
            std::ptr::null_mut()
        }
    }
}

fn boolean(value: bool) -> jboolean {
    if value { JNI_TRUE } else { JNI_FALSE }
}

fn failure(kind: jint, message: Option<String>) -> CaptureError {
    let kind = match kind {
        FAILED_SIZE => CaptureErrorKind::Size,
        FAILED_CAPTURE => CaptureErrorKind::Capture,
        _ => CaptureErrorKind::Encoder,
    };
    let message = message.unwrap_or_else(|| "the screen share failed".into());
    CaptureError::new(kind, message)
}

// ---- computer use's calls ----

/// Attach the accessibility service's call session, replacing any earlier
/// one: its number, or 0 when none could be made.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_callsAttach(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    guard(0, || jlong::try_from(shared().calls.attach()).unwrap_or(0))
}

/// The next call's JSON for `session`, waiting up to `timeout_ms`: null
/// when none came, `{"id":0,"op":"detached"}` when the session is no longer
/// attached, and its worker stops.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_callsNext(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    timeout_ms: jint,
) -> jstring {
    let pulled = guard(None, || {
        let session = u64::try_from(session).ok()?;
        Some(shared().calls.next(session, wait(timeout_ms)))
    });
    match pulled {
        // A call whose string cannot be made is not lost for good: its
        // caller stops waiting at its deadline.
        Some(calls::Pulled::Call(call)) => java_string(&mut env, &call),
        Some(calls::Pulled::Idle) => std::ptr::null_mut(),
        Some(calls::Pulled::Detached) | None => java_string(&mut env, DETACHED),
    }
}

/// Answer call `id` of `session` with an `Outcome`'s JSON and, for a
/// screenshot, the image's bytes (null for none). Whether the answer was
/// taken: false when the call is gone (it ran out of time, the session was
/// replaced).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_callsReply(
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
        let Some(json) = text(env, &json) else {
            return Ok(None);
        };
        let json = json.into_bytes();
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
        Ok(Some((session, id, answer))) => shared().calls.reply(session, id, answer),
        Ok(None) | Err(_) => false,
    });
    clear(&mut env);
    boolean(taken)
}

/// Detach `session` if it is the attached one: what it pulled and what is
/// queued fail, saying the service is off.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_callsDetach(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            shared().calls.detach(session);
        }
    });
}

// ---- a controller's input ----

/// Attach the accessibility service's input session with what it says of
/// the phone (`InputInfo` as JSON), replacing any earlier one: its number,
/// or 0.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputAttach(
    mut env: JNIEnv,
    _class: JClass,
    info: JString,
) -> jlong {
    let info = text(&mut env, &info);
    clear(&mut env);
    guard(0, || {
        let info: InputInfo = info
            .and_then(|info| serde_json::from_str(&info).ok())
            .unwrap_or_default();
        jlong::try_from(shared().input.attach(info)).unwrap_or(0)
    })
}

/// The next op for `session`, waiting up to `timeout_ms`: its code, with
/// its numbers in `meta` and, for a touch, its points in `points` as x, y
/// pairs. A touch: `meta` is the phase, the duration in milliseconds and
/// the count of points. A global action: the action. A key: the code, the
/// meta state and 1 for down. Text: `inputText` gives it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputNext(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    timeout_ms: jint,
    points: JFloatArray,
    meta: JLongArray,
) -> jint {
    let fill = |env: &mut JNIEnv| -> jni::errors::Result<jint> {
        let Ok(session) = u64::try_from(session) else {
            return Ok(DETACHED_CODE);
        };
        // Checked before the pull, so an op is never taken and then lost.
        let room = usize::try_from(env.get_array_length(&points)?).unwrap_or(0);
        if room < 2 * MAX_POINTS
            || usize::try_from(env.get_array_length(&meta)?).unwrap_or(0) < INPUT_META
        {
            return Ok(INVALID);
        }
        let (pulled, cut) = shared().input.next_cut(session, wait(timeout_ms));
        let cut = jlong::try_from(cut).unwrap_or(jlong::MAX);
        let (code, numbers) = match pulled {
            input::Pulled::Idle => return Ok(IDLE),
            input::Pulled::Detached => return Ok(DETACHED_CODE),
            input::Pulled::Op(Op::Touch(touch)) => {
                let mut flat = [0 as jfloat; 2 * MAX_POINTS];
                let path = touch.points.as_slice();
                for (pair, point) in flat.as_chunks_mut::<2>().0.iter_mut().zip(path) {
                    *pair = *point;
                }
                env.set_float_array_region(&points, 0, &flat)?;
                let count = jlong::try_from(path.len()).unwrap_or(0);
                (
                    INPUT_TOUCH,
                    [
                        jlong::from(touch.phase as u8),
                        jlong::from(touch.duration_ms),
                        count,
                        cut,
                    ],
                )
            }
            input::Pulled::Op(Op::Global(action)) => {
                (INPUT_GLOBAL, [jlong::from(action), 0, 0, cut])
            }
            input::Pulled::Op(Op::Key { code, meta, down }) => (
                INPUT_KEY,
                [jlong::from(code), jlong::from(meta), jlong::from(down), cut],
            ),
            input::Pulled::Op(Op::Text(typed)) => {
                *TYPED.lock() = Some((session, typed));
                (INPUT_TEXT, [0, 0, 0, cut])
            }
        };
        env.set_long_array_region(&meta, 0, &numbers)?;
        Ok(code)
    };
    let code = guard(INVALID, || fill(&mut env).unwrap_or(INVALID));
    clear(&mut env);
    code
}

/// The text of the `INPUT_TEXT` op `session` just pulled; null when there
/// is none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputText(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
) -> jstring {
    let typed = guard(None, || {
        let session = u64::try_from(session).ok()?;
        let mut typed = TYPED.lock();
        match typed.take() {
            Some((owner, text)) if owner == session => Some(text),
            other => {
                *typed = other;
                None
            }
        }
    });
    match typed {
        Some(typed) => java_string(&mut env, &typed),
        None => std::ptr::null_mut(),
    }
}

/// Whether an op `session` took under cut count `cut` (`inputNext`'s
/// `meta[3]`) is still wanted: false once the host cut its input since, as
/// it does when a controller loses the phone. Asked after a wait and before
/// Android is called.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputWanted(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
    cut: jlong,
) -> jboolean {
    boolean(guard(false, || {
        match (u64::try_from(session), u64::try_from(cut)) {
            (Ok(session), Ok(cut)) => shared().input.wanted(session, cut),
            _ => false,
        }
    }))
}

/// Android cancelled the stroke `session` held: someone touched the screen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputInterrupted(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            shared().input.interrupted(session);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_inputDetach(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            shared().input.detach(session);
        }
    });
}

// ---- the screen share ----

/// Attach the screen-share service's session, once it holds the owner's
/// consent, with what it says of the phone (`CaptureInfo` as JSON): its
/// number, or 0 for a description that does not read.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureAttach(
    mut env: JNIEnv,
    _class: JClass,
    info: JString,
) -> jlong {
    let info = text(&mut env, &info);
    clear(&mut env);
    guard(0, || {
        let Some(info) = info.and_then(|info| serde_json::from_str::<CaptureInfo>(&info).ok())
        else {
            return 0;
        };
        jlong::try_from(shared().capture.attach(info)).unwrap_or(0)
    })
}

/// The next command for `session`, waiting up to `timeout_ms`: its code,
/// with its numbers in `meta`. Open: the epoch, the codec (0 H.264, 1
/// H.265), the width, the height, the bitrate and the frame rate. Rate: the
/// bitrate. Pause: 1 for paused. Submit: the sample time in microseconds
/// and 1 for a keyframe. Still: the id, the crop's x, y, width and height,
/// the picture's width and height, and the JPEG quality.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureNext(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    timeout_ms: jint,
    meta: JLongArray,
) -> jint {
    let fill = |env: &mut JNIEnv| -> jni::errors::Result<jint> {
        let Ok(session) = u64::try_from(session) else {
            return Ok(DETACHED_CODE);
        };
        if usize::try_from(env.get_array_length(&meta)?).unwrap_or(0) < CAPTURE_META {
            return Ok(INVALID);
        }
        let number = |value: u64| jlong::try_from(value).unwrap_or(jlong::MAX);
        let mut numbers = [0 as jlong; CAPTURE_META];
        let code = match shared().capture.next(session, wait(timeout_ms)) {
            Command::Idle => return Ok(IDLE),
            Command::Detached => return Ok(DETACHED_CODE),
            Command::Open(open) => {
                let codec = match open.codec {
                    Codec::H264 => 0,
                    Codec::H265 => 1,
                };
                numbers[..6].copy_from_slice(&[
                    number(open.epoch),
                    codec,
                    jlong::from(open.width),
                    jlong::from(open.height),
                    jlong::from(open.bitrate),
                    jlong::from(open.fps),
                ]);
                CAPTURE_OPEN
            }
            Command::Close => CAPTURE_CLOSE,
            Command::Rate(bitrate) => {
                numbers[0] = jlong::from(bitrate);
                CAPTURE_RATE
            }
            Command::Pause(paused) => {
                numbers[0] = jlong::from(paused);
                CAPTURE_PAUSE
            }
            Command::Submit(submit) => {
                numbers[0] = number(submit.pts_us);
                numbers[1] = jlong::from(submit.keyframe);
                CAPTURE_SUBMIT
            }
            Command::Still(request) => {
                let still = request.still;
                let [x, y, width, height] = still.crop.map(jlong::from);
                numbers.copy_from_slice(&[
                    number(request.id),
                    x,
                    y,
                    width,
                    height,
                    jlong::from(still.width),
                    jlong::from(still.height),
                    jlong::from(still.quality),
                ]);
                CAPTURE_STILL
            }
        };
        env.set_long_array_region(&meta, 0, &numbers)?;
        Ok(code)
    };
    let code = guard(INVALID, || fill(&mut env).unwrap_or(INVALID));
    clear(&mut env);
    code
}

/// The service built the encoder of `epoch`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureOpened(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    epoch: jlong,
    encoder: JString,
    hardware: jboolean,
) {
    let encoder = text(&mut env, &encoder).unwrap_or_default();
    clear(&mut env);
    guard((), || {
        if let (Ok(session), Ok(epoch)) = (u64::try_from(session), u64::try_from(epoch)) {
            let opened = Opened {
                encoder,
                hardware: hardware != JNI_FALSE,
            };
            shared().capture.opened(session, epoch, Ok(opened));
        }
    });
}

/// The service could not build the encoder of `epoch`: `kind` is 0 for the
/// encoder, 1 for a size it does not take, 2 for the capture.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureOpenFailed(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    epoch: jlong,
    kind: jint,
    message: JString,
) {
    let message = text(&mut env, &message);
    clear(&mut env);
    guard((), || {
        if let (Ok(session), Ok(epoch)) = (u64::try_from(session), u64::try_from(epoch)) {
            shared()
                .capture
                .opened(session, epoch, Err(failure(kind, message)));
        }
    });
}

/// The display composed a picture.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureFrame(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            shared().capture.frame(session);
        }
    });
}

/// The encoder of `epoch` made a unit: `size` bytes at `offset` of the
/// direct `buffer`, copied before this returns. `config` for the encoder's
/// parameter sets alone. Whether it was taken.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureUnit(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    epoch: jlong,
    buffer: JByteBuffer,
    offset: jint,
    size: jint,
    pts_us: jlong,
    config: jboolean,
) -> jboolean {
    let copy = |env: &mut JNIEnv| -> jni::errors::Result<bool> {
        let (Ok(session), Ok(epoch), Ok(offset), Ok(size)) = (
            u64::try_from(session),
            u64::try_from(epoch),
            usize::try_from(offset),
            usize::try_from(size),
        ) else {
            return Ok(false);
        };
        // Both fail for a buffer that is not direct.
        let capacity = env.get_direct_buffer_capacity(&buffer)?;
        let address = env.get_direct_buffer_address(&buffer)?;
        let within = offset.checked_add(size).is_some_and(|end| end <= capacity);
        if !within || address.is_null() || size == 0 {
            return Ok(false);
        }
        // A unit over the limit fails its encoder in the bridge; it is not
        // read past the limit's first byte for that.
        let size = size.min(MAX_UNIT + 1);
        // SAFETY: the direct buffer owns `capacity` bytes at `address`
        // while Kotlin holds it, which is until this call returns, and
        // `offset + size` is within them.
        let bytes = unsafe { std::slice::from_raw_parts(address.add(offset), size) };
        let pts_us = u64::try_from(pts_us).unwrap_or(0);
        Ok(shared()
            .capture
            .unit(session, epoch, bytes, pts_us, config != JNI_FALSE))
    };
    let taken = guard(false, || copy(&mut env).unwrap_or(false));
    clear(&mut env);
    boolean(taken)
}

/// The encoder of `epoch`, or the capture feeding it, failed: `kind` as
/// `captureOpenFailed` takes it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureFailed(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    epoch: jlong,
    kind: jint,
    message: JString,
) {
    let message = text(&mut env, &message);
    clear(&mut env);
    guard((), || {
        if let (Ok(session), Ok(epoch)) = (u64::try_from(session), u64::try_from(epoch)) {
            shared()
                .capture
                .failed(session, epoch, failure(kind, message));
        }
    });
}

/// The display rotated or changed size.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureGeometry(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
    width: jint,
    height: jint,
    rotation: jint,
    density_dpi: jint,
    refresh_mhz: jint,
) {
    guard((), || {
        let side = |value: jint| u32::try_from(value).unwrap_or(0);
        if let Ok(session) = u64::try_from(session) {
            let display = DisplayGeometry {
                width: side(width),
                height: side(height),
                rotation: side(rotation),
                density_dpi: side(density_dpi),
                refresh_mhz: side(refresh_mhz),
            };
            shared().capture.geometry(session, display);
        }
    });
}

/// The service's answer to still `id`: the JPEG, or null with why not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureStill(
    mut env: JNIEnv,
    _class: JClass,
    session: jlong,
    id: jlong,
    jpeg: JByteArray,
    message: JString,
) {
    let outcome = if jpeg.is_null() {
        Err(failure(FAILED_CAPTURE, text(&mut env, &message)))
    } else {
        env.convert_byte_array(&jpeg)
            .map_err(|_| failure(FAILED_CAPTURE, None))
    };
    clear(&mut env);
    guard((), || {
        if let (Ok(session), Ok(id)) = (u64::try_from(session), u64::try_from(id)) {
            shared().capture.still_done(session, id, outcome);
        }
    });
}

/// The owner's consent ended, or the service is going away.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneNative_captureDetach(
    _env: JNIEnv,
    _class: JClass,
    session: jlong,
) {
    guard((), || {
        if let Ok(session) = u64::try_from(session) {
            shared().capture.detach(session);
        }
    });
}
