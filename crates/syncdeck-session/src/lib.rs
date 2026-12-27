//! Persistent session lifecycle, lease tokens, heartbeats, and reconnect state machine.

use rand::RngCore;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use syncdeck_protocol::{
    negotiate_capabilities, HandshakeRequest, HandshakeResponse, HostInfo, ProtocolError,
    SignalingMessage,
};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Default heartbeat interval in milliseconds.
pub const DEFAULT_HEARTBEAT_MS: u64 = 2_500;

/// Logical state of a SyncDeck session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Idle,
    Handshaking,
    Active,
    Reconnecting,
    Terminated,
}

/// Persisted session entry held across transient disconnects and screen locks.
#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub session_id: String,
    pub lease_token: String,
    pub negotiated: HandshakeResponse,
    pub state: SessionState,
    pub conn_gen: u64,
    pub last_heartbeat_at: Instant,
    pub last_acked_media_seq: u64,
    pub idr_pending: bool,
}

/// Errors returned by the session store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Protocol(ProtocolError),
    UnknownSession,
    InvalidLeaseToken,
    AlreadyTerminated,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(e) => write!(f, "{e}"),
            Self::UnknownSession => write!(f, "unknown session_id"),
            Self::InvalidLeaseToken => write!(f, "invalid reconnect lease_token"),
            Self::AlreadyTerminated => write!(f, "session already explicitly terminated"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<ProtocolError> for SessionError {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}

/// Thread-safe persistent session registry enforcing explicit-disconnect-only teardown.
#[derive(Debug, Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<HashMap<String, SessionRecord>>>,
}

impl SessionStore {
    /// Creates an empty session store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Negotiates capabilities and creates a persistent `Active` session with a lease token.
    pub async fn create_session(
        &self,
        req: &HandshakeRequest,
        host: HostInfo,
        media_udp_port: u16,
    ) -> Result<(HandshakeResponse, u64), SessionError> {
        let session_id = format!("sess_{}", Uuid::new_v4());
        let lease_token = generate_lease_token();
        let negotiated = negotiate_capabilities(
            req,
            host,
            session_id.clone(),
            lease_token.clone(),
            media_udp_port,
        )?;

        let conn_gen = 1;
        let record = SessionRecord {
            session_id: session_id.clone(),
            lease_token,
            negotiated: negotiated.clone(),
            state: SessionState::Active,
            conn_gen,
            last_heartbeat_at: Instant::now(),
            last_acked_media_seq: 0,
            idr_pending: true,
        };

        self.inner.lock().await.insert(session_id, record);
        Ok((negotiated, conn_gen))
    }

    /// Records a heartbeat ping and returns a `Pong` response.
    pub async fn record_heartbeat(
        &self,
        session_id: &str,
        seq: u64,
        timestamp_ms: u64,
    ) -> Result<SignalingMessage, SessionError> {
        let mut guard = self.inner.lock().await;
        let rec = guard
            .get_mut(session_id)
            .ok_or(SessionError::UnknownSession)?;
        if rec.state == SessionState::Terminated {
            return Err(SessionError::AlreadyTerminated);
        }
        rec.last_heartbeat_at = Instant::now();
        rec.state = SessionState::Active;
        Ok(SignalingMessage::Pong {
            session_id: session_id.to_string(),
            seq,
            timestamp_ms,
            rx_stats: None,
        })
    }

    /// Marks transport as temporarily dropped ONLY if `conn_gen` matches the active socket.
    /// Never destroys `session_id`; moves to `Reconnecting` hold state instead.
    pub async fn mark_transport_dropped(&self, session_id: &str, conn_gen: u64) -> bool {
        let mut guard = self.inner.lock().await;
        let Some(rec) = guard.get_mut(session_id) else {
            return false;
        };
        if rec.state == SessionState::Terminated || rec.conn_gen != conn_gen {
            return false;
        }
        rec.state = SessionState::Reconnecting;
        true
    }

    /// Silently reattaches a dropped transport using `session_id` + `lease_token`.
    pub async fn reattach(
        &self,
        session_id: &str,
        lease_token: &str,
        seq: u64,
        last_acked_media_seq: u64,
        timestamp_ms: u64,
    ) -> Result<(SignalingMessage, u64), SessionError> {
        let mut guard = self.inner.lock().await;
        let rec = guard
            .get_mut(session_id)
            .ok_or(SessionError::UnknownSession)?;
        if rec.state == SessionState::Terminated {
            return Err(SessionError::AlreadyTerminated);
        }
        if !constant_time_eq(rec.lease_token.as_bytes(), lease_token.as_bytes()) {
            return Err(SessionError::InvalidLeaseToken);
        }

        rec.conn_gen += 1;
        rec.state = SessionState::Active;
        rec.last_heartbeat_at = Instant::now();
        rec.last_acked_media_seq = last_acked_media_seq;
        rec.idr_pending = true;

        let ack = SignalingMessage::ReconnectAck {
            session_id: session_id.to_string(),
            seq,
            timestamp_ms,
            idr_requested: true,
        };
        Ok((ack, rec.conn_gen))
    }

    /// Tears down `session_id` ONLY on explicit user disconnect with a valid lease token.
    pub async fn disconnect_explicit(
        &self,
        session_id: &str,
        lease_token: &str,
    ) -> Result<(), SessionError> {
        let mut guard = self.inner.lock().await;
        let rec = guard
            .get_mut(session_id)
            .ok_or(SessionError::UnknownSession)?;
        if !constant_time_eq(rec.lease_token.as_bytes(), lease_token.as_bytes()) {
            return Err(SessionError::InvalidLeaseToken);
        }
        rec.state = SessionState::Terminated;
        Ok(())
    }

    /// Transitions missed-heartbeat active sessions into `Reconnecting` hold without destroying them.
    pub async fn sweep_missed_heartbeats(&self, now: Instant) -> Vec<String> {
        let mut moved = Vec::new();
        let mut guard = self.inner.lock().await;
        for rec in guard.values_mut() {
            if rec.state == SessionState::Active {
                let threshold = Duration::from_millis(rec.negotiated.persistence.heartbeat_ms * 2);
                if now.duration_since(rec.last_heartbeat_at) > threshold {
                    rec.state = SessionState::Reconnecting;
                    moved.push(rec.session_id.clone());
                }
            }
        }
        moved
    }

    /// Returns a snapshot of the session record if present.
    pub async fn get(&self, session_id: &str) -> Option<SessionRecord> {
        self.inner.lock().await.get(session_id).cloned()
    }
}

fn generate_lease_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use syncdeck_protocol::{
        AudioTrackKind, ClientInfo, ClientOs, HostOs, PersistenceConfig, SessionCapabilities,
        VideoCodec, PROTOCOL_VERSION,
    };

    fn android_handshake() -> HandshakeRequest {
        HandshakeRequest {
            protocol_version: PROTOCOL_VERSION.to_string(),
            client: ClientInfo {
                os: ClientOs::Android,
                app_version: "0.1.0".to_string(),
                device_name: Some("Pixel".to_string()),
            },
            capabilities: SessionCapabilities {
                video_codecs: vec![VideoCodec::H264],
                audio_tracks: vec![AudioTrackKind::Game],
                control: true,
                keymap: true,
                max_fps: 60,
            },
            persistence: PersistenceConfig::default(),
        }
    }

    fn host() -> HostInfo {
        HostInfo {
            os: HostOs::Windows,
            receiver_version: "0.1.0".to_string(),
            device_name: Some("Desktop".to_string()),
        }
    }

    #[tokio::test]
    async fn transport_drop_holds_session_and_reattaches_without_losing_id() {
        let store = SessionStore::new();
        let (resp, gen1) = store
            .create_session(&android_handshake(), host(), 55_100)
            .await
            .expect("create session");

        assert!(store.mark_transport_dropped(&resp.session_id, gen1).await);
        let held = store.get(&resp.session_id).await.expect("session held");
        assert_eq!(held.state, SessionState::Reconnecting);

        let (ack, gen2) = store
            .reattach(&resp.session_id, &resp.lease_token, 2, 140, 9_999)
            .await
            .expect("reattach succeeds");
        assert_eq!(gen2, 2);
        assert!(matches!(
            ack,
            SignalingMessage::ReconnectAck {
                idr_requested: true,
                ..
            }
        ));

        // Stale socket close with gen1 must NOT knock the newly attached gen2 session offline.
        assert!(!store.mark_transport_dropped(&resp.session_id, gen1).await);
        let active = store.get(&resp.session_id).await.expect("still active");
        assert_eq!(active.state, SessionState::Active);
    }

    #[tokio::test]
    async fn rejects_bad_lease_token_and_terminates_only_on_explicit_disconnect() {
        let store = SessionStore::new();
        let (resp, _) = store
            .create_session(&android_handshake(), host(), 55_100)
            .await
            .expect("create session");

        let bad_reattach = store
            .reattach(&resp.session_id, "wrong_token_000000", 1, 0, 1000)
            .await;
        assert_eq!(bad_reattach, Err(SessionError::InvalidLeaseToken));

        store
            .disconnect_explicit(&resp.session_id, &resp.lease_token)
            .await
            .expect("explicit disconnect succeeds");
        let term = store.get(&resp.session_id).await.expect("record exists");
        assert_eq!(term.state, SessionState::Terminated);

        // Cannot reattach after explicit user disconnect.
        let post_term = store
            .reattach(&resp.session_id, &resp.lease_token, 2, 0, 2000)
            .await;
        assert_eq!(post_term, Err(SessionError::AlreadyTerminated));
    }

    #[tokio::test]
    async fn rapid_wifi_roam_50_cycles_preserves_session_id() {
        let store = SessionStore::new();
        let (resp, mut gen) = store
            .create_session(&android_handshake(), host(), 55_100)
            .await
            .expect("create session");

        for cycle in 1..=50u64 {
            assert!(store.mark_transport_dropped(&resp.session_id, gen).await);
            let (_, next_gen) = store
                .reattach(
                    &resp.session_id,
                    &resp.lease_token,
                    cycle,
                    cycle * 120,
                    cycle * 1_000,
                )
                .await
                .expect("roam reattach");
            gen = next_gen;
        }

        let snap = store.get(&resp.session_id).await.expect("session intact");
        assert_eq!(snap.conn_gen, 51);
        assert_eq!(snap.state, SessionState::Active);
    }
}
