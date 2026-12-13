use super::*;
use crate::{
    Display,
    protocol::{HostMessage, NoticeCode, SessionState, VideoSize},
    shared::EngineState,
};

fn streaming(generation: u64) -> EngineState {
    let mut engine = EngineState::connecting(true);
    engine.record = StateRecord {
        room: None,
        access: None,
        state: SessionState::Streaming,
        generation,
        display: Some(Display {
            id: 1,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        }),
        video: Some(VideoSize {
            width: 64,
            height: 64,
        }),
        ..engine.record
    };
    engine.encoder_dwell = Some(Duration::from_millis(3));
    engine
}

mod listed;
