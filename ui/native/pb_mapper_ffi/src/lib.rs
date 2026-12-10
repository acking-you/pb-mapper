//! FFI interface for pb-mapper UI.

mod callback;
mod cli;
mod client;
mod computer_use;
mod config;
mod ctl;
mod desktop;
mod desktop_computers;
#[cfg(target_os = "android")]
mod desktop_jni;
mod desktop_video;
mod disk_log;
mod error;
mod events;
mod galaxy;
mod handle;
mod logging;
// The Android services' natives. Built for tests everywhere too: nothing in
// it is Android's, so every platform type-checks and lints it.
#[cfg(any(target_os = "android", test))]
mod phone_jni;
// A viewer and an agent against this phone, for the emulator job: behind a
// feature no release enables, and built for tests everywhere like the
// natives above.
#[cfg(all(feature = "phone-probe", any(target_os = "android", test)))]
mod phone_probe;
mod relay;
mod response;
mod server;
mod service;
mod state;
#[cfg(test)]
pub(crate) mod test_support;
mod tunnel_events;
mod update;

use better_mimalloc_rs::MiMalloc;

// The C surface the app looks up, and the handle type. `no_mangle` exports
// each symbol either way; listed here, every one is in one place.
pub use cli::{NOT_A_COMMAND, pb_mapper_cli_main};
pub use client::{
    pb_mapper_connect_service, pb_mapper_delete_client_config, pb_mapper_disconnect_service,
    pb_mapper_get_client_configs_json, pb_mapper_get_client_status_json,
};
pub use config::{
    pb_mapper_get_config_json, pb_mapper_reveal_isolated_admin_key, pb_mapper_update_config,
};
pub use desktop::{
    PbDesktopViewV1, PbDesktopViewV2, pb_mapper_desktop_call_json, pb_mapper_desktop_view_v1,
    pb_mapper_desktop_view_v2, pb_mapper_desktop_viewer_call_json,
};
#[cfg(target_os = "android")]
pub use desktop_jni::{
    Java_com_pb_1mapper_ui_DesktopVideoNative_attach,
    Java_com_pb_1mapper_ui_DesktopVideoNative_detach,
    Java_com_pb_1mapper_ui_DesktopVideoNative_failed,
    Java_com_pb_1mapper_ui_DesktopVideoNative_instanceToken,
    Java_com_pb_1mapper_ui_DesktopVideoNative_keyframe,
    Java_com_pb_1mapper_ui_DesktopVideoNative_next,
    Java_com_pb_1mapper_ui_DesktopVideoNative_presented,
    Java_com_pb_1mapper_ui_DesktopVideoNative_report,
};
pub use desktop_video::{
    PbDesktopVideoMetaV1, pb_mapper_desktop_instance_token_v1, pb_mapper_desktop_video_attach_v1,
    pb_mapper_desktop_video_detach_v1, pb_mapper_desktop_video_failed_v1,
    pb_mapper_desktop_video_keyframe_v1, pb_mapper_desktop_video_next_v1,
    pb_mapper_desktop_video_presented_v1, pb_mapper_desktop_video_report_v1,
};
#[cfg(feature = "desktop-test-source")]
pub use desktop_video::{
    pb_mapper_desktop_video_test_source_pause_v1, pb_mapper_desktop_video_test_source_stop_v1,
    pb_mapper_desktop_video_test_source_v1,
};
pub use events::pb_mapper_set_change_callback;
pub use galaxy::pb_mapper_galaxy_frame_v1;
pub use handle::{
    PbMapperHandle, pb_mapper_create, pb_mapper_destroy, pb_mapper_set_app_dir,
    pb_mapper_start_control_server,
};
pub use logging::{
    pb_mapper_free_string, pb_mapper_init_logging, pb_mapper_set_log_callback,
    pb_mapper_shutdown_logging,
};
#[cfg(target_os = "android")]
pub use phone_jni::{
    Java_com_pb_1mapper_ui_PhoneNative_callsAttach, Java_com_pb_1mapper_ui_PhoneNative_callsDetach,
    Java_com_pb_1mapper_ui_PhoneNative_callsNext, Java_com_pb_1mapper_ui_PhoneNative_callsReply,
    Java_com_pb_1mapper_ui_PhoneNative_captureAttach,
    Java_com_pb_1mapper_ui_PhoneNative_captureDetach,
    Java_com_pb_1mapper_ui_PhoneNative_captureFailed,
    Java_com_pb_1mapper_ui_PhoneNative_captureFrame,
    Java_com_pb_1mapper_ui_PhoneNative_captureGeometry,
    Java_com_pb_1mapper_ui_PhoneNative_captureNext,
    Java_com_pb_1mapper_ui_PhoneNative_captureOpenFailed,
    Java_com_pb_1mapper_ui_PhoneNative_captureOpened,
    Java_com_pb_1mapper_ui_PhoneNative_captureStill,
    Java_com_pb_1mapper_ui_PhoneNative_captureUnit, Java_com_pb_1mapper_ui_PhoneNative_inputAttach,
    Java_com_pb_1mapper_ui_PhoneNative_inputDetach,
    Java_com_pb_1mapper_ui_PhoneNative_inputInterrupted,
    Java_com_pb_1mapper_ui_PhoneNative_inputNext, Java_com_pb_1mapper_ui_PhoneNative_inputText,
    Java_com_pb_1mapper_ui_PhoneNative_inputWanted,
};
#[cfg(all(feature = "phone-probe", target_os = "android"))]
pub use phone_probe::{
    Java_com_pb_1mapper_ui_PhoneProbe_computer, Java_com_pb_1mapper_ui_PhoneProbe_leave,
    Java_com_pb_1mapper_ui_PhoneProbe_picture, Java_com_pb_1mapper_ui_PhoneProbe_session,
};
pub use relay::pb_mapper_relay_call_json;
pub use server::{
    pb_mapper_force_refresh_server_status_json, pb_mapper_get_local_server_status_json,
    pb_mapper_get_server_status_detail_json, pb_mapper_get_service_conns_json,
    pb_mapper_start_server, pb_mapper_stop_server,
};
pub use service::{
    pb_mapper_delete_service_config, pb_mapper_get_service_configs_json,
    pb_mapper_get_service_status_json, pb_mapper_register_service, pb_mapper_unregister_service,
};
pub use tunnel_events::pb_mapper_tunnel_events_call_json;
pub use update::pb_mapper_ed25519_verify_v1;

#[global_allocator]
static GLOBAL_ALLOCATOR: MiMalloc = MiMalloc;
