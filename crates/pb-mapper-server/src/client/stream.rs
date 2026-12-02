//! Finding a subscriber a provider's stream: ask the routing manager for a
//! registration, wait for its acknowledgement and its stream, and move on to
//! another, or wait for a replacement, when one falls silent. A subscribe whose
//! subscriber left keeps its place until the registration it asked answers.
use super::*;

pub(super) struct ReadyStream {
    pub(super) server_stream: RelayStream,
    pub(super) server_session: ServerHeaderSession,
    pub(super) server: ConnLease,
    pub(super) codec_key: Option<AesKeyType>,
    pub(super) is_datagram: bool,
    pub(super) data_protocol: Option<u16>,
}

/// How a subscribe's wait for a stream ended, short of an error.
pub(super) enum Setup {
    Ready(ReadyStream),
    /// The manager refused the subscribe, with `refusal` for the subscriber.
    Refused {
        refusal: PbConnResponse,
        reason: String,
    },
    /// The subscriber left, and nothing more is asked on its behalf.
    Abandoned(Abandoned),
}

/// A subscribe whose subscriber has left, while the registration asked last
/// still owes it an answer.
///
/// That registration still gets the verdict it would with the subscriber
/// waiting: until `until`, the end of the subscribe's recovery, the subscribe
/// keeps its place, so that the routing manager still takes that
/// registration's late answer for it. An acknowledgement teaches the
/// registration's budget, and either answer readmits it.
pub(super) struct Abandoned {
    /// Why the subscriber left.
    pub(super) reason: std::io::Error,
    /// The routing manager's answers to this subscribe.
    pub(super) receiver: ConnTaskReceiver,
    /// The generation of the registration asked last, if any was.
    pub(super) asked: Option<u64>,
    pub(super) until: Instant,
}

impl Abandoned {
    /// Keep the subscribe's place until the registration asked last answers,
    /// `until` passes, or `deadline`, the end of the subscribe's setup, does.
    /// A stream that comes is dropped. Answers why the subscriber left.
    pub(super) async fn settle(self, deadline: Instant) -> std::io::Error {
        let Self {
            reason,
            receiver,
            asked,
            until,
        } = self;
        if let Some(generation) = asked {
            let answered = async {
                while let Ok(answer) = receiver.recv().await {
                    if let ConnTask::StreamAck {
                        server_generation, ..
                    }
                    | ConnTask::StreamResp {
                        server_generation, ..
                    } = answer
                        && server_generation == generation
                    {
                        break;
                    }
                }
            };
            let _ = timeout_at(until.min(deadline), answered).await;
        }
        reason
    }
}

/// The subscriber's connection while the relay finds it a stream, and why
/// the subscriber left, once it has.
pub(super) struct Subscriber<'a> {
    pub(super) conn: &'a mut RelayStream,
    pub(super) left: Option<std::io::Error>,
}

impl Subscriber<'_> {
    /// `work`'s result, noting on the way whether the subscriber leaves.
    /// Leaving does not cut `work` short: what the relay waits for on a
    /// subscriber's behalf, a registration owes it, and the relay's verdict on
    /// that registration is the same whether or not anyone still waits.
    pub(super) async fn meanwhile<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        if self.left.is_none() {
            tokio::select! {
                biased;
                source = subscriber_gone(self.conn) => self.left = Some(source),
                done = &mut work => return done,
            }
        }
        work.await
    }

    /// `work`'s result, unless the subscriber has left or leaves first, which
    /// drops `work` and answers why it left: for asking on the subscriber's
    /// behalf, which nothing does once it has gone.
    pub(super) async fn unless_gone<T>(
        &mut self,
        work: impl Future<Output = T>,
    ) -> std::result::Result<T, std::io::Error> {
        if let Some(source) = self.left.take() {
            return Err(source);
        }
        tokio::select! {
            biased;
            source = subscriber_gone(self.conn) => Err(source),
            done = work => Ok(done),
        }
    }
}

/// Why the subscriber is gone, once its connection ends, fails or carries
/// data. A subscriber sends nothing before its subscribe answer, so any of the
/// three means it is no longer waiting for one. Dropped before it resolves, it
/// has read nothing.
pub(super) async fn subscriber_gone(conn: &mut RelayStream) -> std::io::Error {
    let mut byte = [0_u8; 1];
    match conn.read(&mut byte).await {
        Ok(0) => std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the subscriber closed its connection",
        ),
        Ok(_) => std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the subscriber sent data before its subscribe answer",
        ),
        Err(error) => error,
    }
}

/// Until the routing manager says a registration may serve this waiting
/// subscribe. With no request outstanding, a `SubcribeRetry` can only be that
/// word; anything else is from a registration the subscribe passed over, and
/// is dropped, as it is while a request is outstanding.
pub(super) async fn replacement_may_serve(receiver: &ConnTaskReceiver) {
    while let Ok(task) = receiver.recv().await {
        if matches!(task, ConnTask::SubcribeRetry { .. }) {
            return;
        }
    }
}

/// How long after a suspected connection is retired a subscribe still waits
/// for the replacement to register.
pub(super) const REPLACEMENT_MARGIN: Duration = Duration::from_millis(200);

/// Until when a subscribe that has just suspected a connection, whose
/// acknowledgement it waited `ack_timeout` for, waits for its replacement.
///
/// The relay retires that connection one grace from now, the grace being the
/// suspect grace or the connection's doubled acknowledgement budget (see
/// `on_suspect`), and a replacement registers only after that. Counted from
/// the subscribe's start instead, the wait ran out before the retirement for
/// any provider the relay had learned to wait more than 500 ms for, and for
/// any whose acknowledgement timer fired late.
///
/// The setup timeout still ends the wait, which cuts it short for a budget
/// past about 1.6 s, and so does the subscriber leaving: this can outlast a
/// client's own attempt, after which the client closes its connection and
/// tries again.
pub(super) fn replacement_deadline(ack_timeout: Duration) -> Instant {
    let grace = pb_mapper_core::config::control_suspect_grace().max(ack_timeout.saturating_mul(2));
    Instant::now() + grace + REPLACEMENT_MARGIN
}

/// Find the subscriber a stream: ask the routing manager for a registration,
/// wait for its acknowledgement and then its stream, and move on to another
/// registration, or wait for a replacement, when one falls silent.
///
/// A subscriber that leaves is asked for no more. Each wait already under way
/// still runs to its deadline, with the same verdict on its registration as
/// for a subscriber still waiting, and then the subscribe ends with
/// [`Setup::Abandoned`], or with the stream that came, which is dropped.
pub(super) async fn get_server_stream(
    key: ImutableKey,
    conn_id: RemoteConnId,
    task_sender: ManagerTaskSender,
    selected: Option<(RemoteConnId, u64)>,
    subscriber: &mut Subscriber<'_>,
) -> Result<Setup> {
    let (sender, receiver) = kanal::bounded_async(DEFAULT_CLIENT_CHAN_CAP);
    let ready_timeout = stream_ready_timeout();
    let recovery_timeout = stream_recovery_timeout().max(
        pb_mapper_core::config::control_suspect_grace() + stream_ack_timeout() + REPLACEMENT_MARGIN,
    );
    let mut recovery_deadline = Instant::now() + recovery_timeout;
    let mut excluded_server_conns = Vec::new();
    // The generation of the registration last asked for a stream for this
    // subscribe, whose answers the routing manager passes on to it until
    // another is asked.
    let mut asked = None;

    'attempt: loop {
        let request = ManagerTask::Subcribe {
            key: key.clone(),
            conn_id,
            conn_sender: sender.clone(),
            excluded_server_conns: excluded_server_conns.clone(),
            selected,
        };
        let sent = match subscriber.unless_gone(task_sender.send(request)).await {
            Ok(sent) => sent,
            Err(reason) => {
                return Ok(Setup::Abandoned(Abandoned {
                    reason,
                    receiver,
                    asked,
                    until: recovery_deadline,
                }));
            }
        };
        sent.context(ClientConnSendSubcribeSnafu {
            key: key.clone(),
            conn_id,
        })?;
        tracing::debug!(
            event = "subscribe_task_sent",
            key = %key,
            client_conn_id = %conn_id,
            excluded_server_conns = ?excluded_server_conns,
            "subscribe task sent to manager"
        );

        // Bounded by the caller's setup timeout, which covers this whole exchange.
        let resp = loop {
            let resp = subscriber.meanwhile(receiver.recv()).await.context(
                ClientConnRecvSubcribeRespSnafu {
                    key: key.clone(),
                    conn_id,
                },
            )?;
            // An ACK/data socket from the previous candidate can arrive while
            // the next selection is queued. It cannot become that selection's
            // response; dropping it preserves the generation boundary.
            if matches!(
                resp,
                ConnTask::StreamAck { .. } | ConnTask::StreamResp { .. }
            ) {
                continue;
            }
            break resp;
        };

        let (codec_key, is_datagram, server_conn_id, server_generation, ack_timeout) = match resp {
            ConnTask::SubcribeResp {
                ack_timeout,
                need_codec,
                is_datagram,
                server_conn_id,
                server_generation,
            } => {
                asked = Some(server_generation);
                let codec_key = if need_codec {
                    Some(gen_random_key())
                } else {
                    None
                };
                tracing::debug!(
                    event = "subscribe_response_received",
                    key = %key,
                    client_conn_id = %conn_id,
                    server_conn_id = %server_conn_id,
                    server_generation,
                    need_codec,
                    is_datagram,
                    codec_enabled = codec_key.is_some(),
                    "subscribe response received from manager"
                );
                (
                    codec_key,
                    is_datagram,
                    server_conn_id,
                    server_generation,
                    ack_timeout,
                )
            }
            ConnTask::SubcribeFailed {
                code,
                reason,
                retryable,
            } => {
                tracing::warn!(
                    event = "subscribe_failed",
                    key = %key,
                    client_conn_id = %conn_id,
                    reason = %reason,
                    "subscribe failed before stream forwarding"
                );
                let refusal = PbConnResponse::error(code, &reason, retryable);
                return Ok(Setup::Refused { refusal, reason });
            }
            ConnTask::SubcribeRetry { reason } => {
                if Instant::now() < recovery_deadline {
                    tracing::info!(
                        event = "subscribe_waiting_for_replacement",
                        key = %key,
                        client_conn_id = %conn_id,
                        reason = %reason,
                        excluded_server_conns = ?excluded_server_conns,
                        recovery_timeout = ?recovery_timeout,
                        "waiting for replacement server control connection"
                    );
                    // Asked again when the routing manager says a
                    // registration may serve it, and not before: until then
                    // it would find what it just found.
                    let woken = subscriber
                        .unless_gone(timeout_at(
                            recovery_deadline,
                            replacement_may_serve(&receiver),
                        ))
                        .await;
                    match woken {
                        Ok(Ok(())) => continue 'attempt,
                        Ok(Err(_)) => {}
                        Err(reason) => {
                            return Ok(Setup::Abandoned(Abandoned {
                                reason,
                                receiver,
                                asked,
                                until: recovery_deadline,
                            }));
                        }
                    }
                }
                tracing::warn!(
                    event = "subscribe_recovery_timeout",
                    key = %key,
                    client_conn_id = %conn_id,
                    reason = %reason,
                    recovery_timeout = ?recovery_timeout,
                    "subscribe recovery timed out"
                );
                // What a subscribe that may not wait for a replacement is
                // told at once.
                let refusal = PbConnResponse::error(SERVICE_NOT_AVAILABLE, &reason, true);
                return Ok(Setup::Refused { refusal, reason });
            }
            _ => ClientConnSubcribeRespNotMatchSnafu {
                key: key.clone(),
                conn_id,
            }
            .fail()?,
        };

        // As a rule the acknowledgement, or the stream, which implies it.
        let ack_due = Instant::now() + ack_timeout;
        let Ok(resp) = subscriber
            .meanwhile(timeout_at(ack_due, receiver.recv()))
            .await
        else {
            tracing::warn!(
                event = "server_stream_ack_timeout",
                key = %key,
                client_conn_id = %conn_id,
                server_conn_id = %server_conn_id,
                server_generation,
                timeout = ?ack_timeout,
                "timed out waiting for server stream ack"
            );
            // Out of rotation at once, for its silence.
            suspect_server_conn(&task_sender, key.clone(), server_conn_id, server_generation).await;
            excluded_server_conns.push((server_conn_id, server_generation));
            recovery_deadline = recovery_deadline.max(replacement_deadline(ack_timeout));
            continue 'attempt;
        };
        let resp = resp.context(ClientConnRecvStreamSnafu {
            key: key.clone(),
            conn_id,
        })?;

        match resp {
            ConnTask::StreamResp {
                data_protocol,
                server,
                server_generation: response_generation,
                stream,
                session: stream_session,
            } if response_generation == server_generation => {
                return Ok(Setup::Ready(ReadyStream {
                    server_stream: stream,
                    server_session: stream_session,
                    server,
                    codec_key,
                    is_datagram,
                    data_protocol,
                }));
            }
            ConnTask::StreamAck {
                server_id,
                server_generation: response_generation,
            } if server_id == server_conn_id && response_generation == server_generation => {
                tracing::debug!(
                    event = "server_stream_ack_received",
                    key = %key,
                    client_conn_id = %conn_id,
                    server_conn_id = %server_id,
                    server_generation,
                    "server stream ack received"
                );
            }
            _ => {
                tracing::warn!(
                    event = "server_stream_ack_unexpected_task",
                    key = %key,
                    client_conn_id = %conn_id,
                    server_conn_id = %server_conn_id,
                    server_generation,
                    "unexpected task while waiting for server stream ack"
                );
                excluded_server_conns.push((server_conn_id, server_generation));
                continue 'attempt;
            }
        }

        let ready_timeout = ready_timeout.max(ack_timeout.saturating_mul(2));
        let resp = match subscriber
            .meanwhile(timeout(ready_timeout, receiver.recv()))
            .await
        {
            Ok(resp) => resp.context(ClientConnRecvStreamSnafu {
                key: key.clone(),
                conn_id,
            })?,
            Err(_) => {
                tracing::warn!(
                    event = "server_stream_wait_timeout",
                    key = %key,
                    client_conn_id = %conn_id,
                    server_conn_id = %server_conn_id,
                    server_generation,
                    timeout = ?ready_timeout,
                    "timed out waiting for server stream after ack"
                );
                suspect_server_conn(&task_sender, key.clone(), server_conn_id, server_generation)
                    .await;
                excluded_server_conns.push((server_conn_id, server_generation));
                recovery_deadline = recovery_deadline.max(replacement_deadline(ack_timeout));
                continue 'attempt;
            }
        };

        if let ConnTask::StreamResp {
            data_protocol,
            server,
            server_generation: response_generation,
            stream,
            session: stream_session,
        } = resp
        {
            if response_generation == server_generation {
                return Ok(Setup::Ready(ReadyStream {
                    server_stream: stream,
                    server_session: stream_session,
                    server,
                    codec_key,
                    is_datagram,
                    data_protocol,
                }));
            }
            tracing::warn!(
                event = "server_stream_generation_mismatch",
                key = %key,
                client_conn_id = %conn_id,
                expected_server_conn_id = %server_conn_id,
                expected_generation = server_generation,
                server_conn_id = %server.conn_id(),
                response_generation,
                "ignoring stale server stream response"
            );
            excluded_server_conns.push((server_conn_id, server_generation));
            continue 'attempt;
        }

        ClientConnStreamRespNotMatchSnafu {
            key: key.clone(),
            conn_id,
        }
        .fail()?
    }
}
