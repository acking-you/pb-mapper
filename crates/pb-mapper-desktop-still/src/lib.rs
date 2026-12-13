//! A single, lazy worker for the independent still source of a desktop
//! room. Calling thread C never waits for the platform, a JPEG encoder,
//! an observer or a full queue. An expired request can finish but cannot
//! supply the result of a later request, even on the same display.
use pb_mapper_desktop_proto::{DesktopContext, DesktopKind, Display, protocol::MAX_PAYLOAD};
use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
};

struct Request {
    id: u64,
    context: DesktopContext,
}

struct Channel {
    submit: SyncSender<Request>,
    answer: Receiver<(Request, io::Result<Vec<u8>>)>,
    busy: bool,
}

#[derive(Default)]
pub struct Worker(Option<Channel>);

impl Worker {
    /// Run at most one readback and encode at a time, on a source built
    /// on the worker thread. Only the construction closure crosses threads.
    pub fn poll<T, F>(
        &mut self,
        id: u64,
        expected: &DesktopContext,
        factory: impl FnOnce() -> F,
        observe: impl Fn(&mut T, &Display) -> io::Result<Vec<u8>> + Send + 'static,
    ) -> io::Result<Option<Vec<u8>>>
    where
        T: 'static,
        F: FnOnce() -> Option<T> + Send + 'static,
    {
        if expected.desktop != DesktopKind::Ordinary || id == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ordinary desktop required",
            ));
        }
        let channel = match &mut self.0 {
            Some(channel) => channel,
            slot @ None => {
                let (submit, jobs) = mpsc::sync_channel::<Request>(1);
                let (finish, answer) = mpsc::sync_channel(1);
                let build = factory();
                std::thread::Builder::new()
                    .name("pb-desktop-still".into())
                    .spawn(move || {
                        let mut source = build();
                        while let Ok(job) = jobs.recv() {
                            let result = match &mut source {
                                Some(source) => {
                                    observe(source, &job.context.display).and_then(bounded)
                                }
                                None => Err(io::Error::new(
                                    io::ErrorKind::Unsupported,
                                    "independent stills unavailable",
                                )),
                            };
                            if finish.send((job, result)).is_err() {
                                break;
                            }
                        }
                    })?;
                slot.insert(Channel {
                    submit,
                    answer,
                    busy: false,
                })
            }
        };
        if channel.busy {
            match channel.answer.try_recv() {
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => {
                    return Err(io::Error::other("still source ended"));
                }
                Ok((done, result)) => {
                    channel.busy = false;
                    if done.id == id && done.context == *expected {
                        return result.map(Some);
                    }
                }
            }
        }
        channel
            .submit
            .try_send(Request {
                id,
                context: expected.clone(),
            })
            .map_err(|_| io::Error::other("still source closed"))?;
        channel.busy = true;
        Ok(None)
    }
}

/// Same bound as the JPEG payload on the desktop wire.
pub fn bounded(jpeg: Vec<u8>) -> io::Result<Vec<u8>> {
    if (1..=MAX_PAYLOAD).contains(&jpeg.len()) {
        Ok(jpeg)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid still size",
        ))
    }
}
