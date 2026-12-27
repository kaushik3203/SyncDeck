//! SyncDeck Desktop Receiver: mDNS discovery, capability handshake, persistent session,
//! dual-ingest video/audio pipeline, OS hardware decode, separated audio routing,
//! Android control/keymap bridge, local Honest Onboarding UI, and borderless cast window.

mod platform;

use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use syncdeck_audio::MultiTrackAudioEngine;
use syncdeck_control::{create_control_bridge, ControlBridge};
use syncdeck_decode::{create_hardware_decoder, inspect_h264_annex_b, HardwareVideoDecoder};
use syncdeck_discovery::{
    detect_ap_isolation_risk, enumerate_lan_ipv4, MdnsAdvertiser, ServiceAdvertisement,
};
use syncdeck_ingest::{DualIngestPipeline, IngestOutput, TARGET_FPS};
use syncdeck_obs_output::{
    run_borderless_cast_window, CastInputEvent, CastTouchPhase, FrameNotifier,
};
use syncdeck_protocol::{
    AudioTrackKind, ControlEventKind, DisconnectReason, HandshakeRequest, HostInfo, HostOs,
    SignalingMessage, TouchAction, VideoCodec, MAX_SIGNALING_FRAME_BYTES, PROTOCOL_VERSION,
};
use syncdeck_session::{SessionState, SessionStore};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc as tokio_mpsc, Mutex};

const UI_HTML: &str = include_str!("../../ui/index.html");
const UI_CSS: &str = include_str!("../../ui/styles.css");
const UI_JS: &str = include_str!("../../ui/app.js");

struct CliArgs {
    port: u16,
    media_port: u16,
    ui_port: u16,
    enable_mdns: bool,
    cast_window: bool,
}

impl CliArgs {
    fn parse() -> Self {
        let mut port = 55_100u16;
        let mut media_port = 55_101u16;
        let mut ui_port = 55_102u16;
        let mut enable_mdns = true;
        let mut cast_window = true;
        let mut args = std::env::args().skip(1);

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--port" => {
                    if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                        port = v;
                    }
                }
                "--media-port" => {
                    if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                        media_port = v;
                    }
                }
                "--ui-port" => {
                    if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                        ui_port = v;
                    }
                }
                "--no-mdns" => enable_mdns = false,
                "--cast-window" => cast_window = true,
                "--headless" => cast_window = false,
                _ => {}
            }
        }

        Self {
            port,
            media_port,
            ui_port,
            enable_mdns,
            cast_window,
        }
    }
}

#[derive(Serialize)]
struct UiAudioEndpoint {
    id: String,
    label: String,
    is_default: bool,
}

#[derive(Serialize)]
struct UiStateSnapshot {
    session_id: Option<String>,
    state: String,
    can_control: bool,
    anticheat_acknowledged: bool,
    control_dispatched: usize,
    frames_received: u64,
    audio_game_packets: u64,
    audio_mic_packets: u64,
    audio_endpoints: Vec<UiAudioEndpoint>,
    sleep_inhibit_active: bool,
    lan_ips: Vec<String>,
    firewall_rule_present: Option<bool>,
    firewall_hint: String,
    ap_isolation_warning: Option<String>,
}

#[derive(Deserialize)]
struct AudioRoutePayload {
    track: String,
    device_id: Option<String>,
}

#[derive(Serialize)]
struct ErrorResp {
    error: String,
}

struct ActiveControlState {
    session_id: String,
    lease_token: String,
    bridge: Box<dyn ControlBridge>,
    outbound_tx: tokio_mpsc::Sender<OutboundFrame>,
    control_seq: u64,
    sleep_guard: Box<dyn platform::SleepAssertion>,
}

enum OutboundFrame {
    Handshake(syncdeck_protocol::HandshakeResponse),
    Signal(SignalingMessage),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::parse();

    if args.cast_window {
        let (input_tx, input_rx) = std::sync::mpsc::channel::<CastInputEvent>();
        run_borderless_cast_window(
            Some(platform::platform_name()),
            Some(input_tx),
            move |frame_notifier| {
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
                    if let Err(err) =
                        rt.block_on(run_receiver(args, Some(frame_notifier), Some(input_rx)))
                    {
                        eprintln!("[receiver] fatal error: {err}");
                    }
                });
            },
        )
        .map_err(|e| e.into())
    } else {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(run_receiver(args, None, None))
    }
}

async fn run_receiver(
    args: CliArgs,
    frame_notifier: Option<FrameNotifier>,
    cast_input_rx: Option<std::sync::mpsc::Receiver<CastInputEvent>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let lan_ips = enumerate_lan_ipv4();
    if let Some(warn) = detect_ap_isolation_risk(&lan_ips) {
        eprintln!("[discovery][warn] {warn}");
    }

    let listener = TcpListener::bind(("0.0.0.0", args.port)).await?;
    let actual_port = listener.local_addr()?.port();

    let std_udp = {
        use socket2::{Domain, Protocol, Socket, Type};
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
        sock.set_nonblocking(true)?;
        let addr: SocketAddr = format!("0.0.0.0:{}", args.media_port).parse()?;
        sock.bind(&addr.into())?;
        std::net::UdpSocket::from(sock)
    };
    let udp_sink = UdpSocket::from_std(std_udp)?;
    let actual_media_port = udp_sink.local_addr()?.port();

    let ui_listener = TcpListener::bind(("127.0.0.1", args.ui_port)).await?;
    let actual_ui_port = ui_listener.local_addr()?.port();

    let advertiser = if args.enable_mdns && !lan_ips.is_empty() {
        let ad = ServiceAdvertisement {
            instance_name: format!("SyncDeck-{}", platform::platform_name()),
            port: actual_port,
            host_os: HostOs::current(),
            receiver_version: env!("CARGO_PKG_VERSION").to_string(),
            bind_ips: lan_ips.clone(),
        };
        match MdnsAdvertiser::start(&ad) {
            Ok(adv) => {
                println!(
                    "[discovery] advertising {} on {:?}:{}",
                    adv.fullname(),
                    lan_ips,
                    actual_port
                );
                Some(adv)
            }
            Err(err) => {
                eprintln!("[discovery][warn] mDNS unavailable: {err}");
                None
            }
        }
    } else {
        println!("[discovery] mDNS disabled or no LAN IPv4; listening locally");
        None
    };

    let audio_engine = MultiTrackAudioEngine::new()?;
    let endpoint_count = audio_engine.output_devices().map(|d| d.len()).unwrap_or(0);
    let audio_engine = Arc::new(Mutex::new(audio_engine));

    println!(
        "SyncDeck Desktop Receiver ready (protocol={}, tcp={}, udp_sink={}, ui=http://127.0.0.1:{}, decode={}, audio={} [{} endpoints], window={})",
        PROTOCOL_VERSION,
        actual_port,
        actual_media_port,
        actual_ui_port,
        syncdeck_decode::active_backend_name(),
        syncdeck_audio::active_backend_name(),
        endpoint_count,
        syncdeck_obs_output::CAST_WINDOW_TITLE,
    );

    let store = SessionStore::new();
    let active_ingest: Arc<Mutex<Option<DualIngestPipeline>>> = Arc::new(Mutex::new(None));
    let active_control: Arc<Mutex<Option<ActiveControlState>>> = Arc::new(Mutex::new(None));
    let tcp_frames_received = Arc::new(AtomicU64::new(0));
    let latest_video_pts_us = Arc::new(AtomicU64::new(0));
    let diag_info = Arc::new((
        lan_ips.iter().map(ToString::to_string).collect::<Vec<_>>(),
        detect_ap_isolation_risk(&lan_ips),
        platform::inspect_firewall(actual_port, actual_media_port),
    ));

    spawn_udp_ingest_task(
        udp_sink,
        active_ingest.clone(),
        audio_engine.clone(),
        active_control.clone(),
        latest_video_pts_us.clone(),
    );
    spawn_frame_pacer_task(
        active_ingest.clone(),
        frame_notifier.clone(),
        latest_video_pts_us.clone(),
    );
    if let Some(input_rx) = cast_input_rx {
        spawn_cast_input_forwarder(input_rx, active_control.clone());
    }
    spawn_heartbeat_sweeper(store.clone());
    spawn_ui_http_server(
        ui_listener,
        store.clone(),
        active_ingest.clone(),
        audio_engine.clone(),
        active_control.clone(),
        tcp_frames_received.clone(),
        diag_info,
    );

    let host_info = HostInfo {
        os: HostOs::current(),
        receiver_version: env!("CARGO_PKG_VERSION").to_string(),
        device_name: Some(format!("SyncDeck-{}", platform::platform_name())),
    };

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                let (stream, peer) = accept_res?;
                let store_cloned = store.clone();
                let ingest_cloned = active_ingest.clone();
                let audio_cloned = audio_engine.clone();
                let control_cloned = active_control.clone();
                let host_cloned = host_info.clone();
                let notifier_cloned = frame_notifier.clone();
                let tcp_frames_cloned = tcp_frames_received.clone();
                let latest_pts_cloned = latest_video_pts_us.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_connection(
                        stream,
                        peer,
                        store_cloned,
                        ingest_cloned,
                        audio_cloned,
                        control_cloned,
                        host_cloned,
                        actual_media_port,
                        notifier_cloned,
                        tcp_frames_cloned,
                        latest_pts_cloned,
                    )
                    .await
                    {
                        eprintln!("[session][{peer}] connection closed with error: {err}");
                    }
                });
            }
            _ = tokio::signal::ctrl_c() => {
                println!("[receiver] shutting down cleanly");
                break;
            }
        }
    }

    if let Some(adv) = advertiser {
        adv.shutdown();
    }
    Ok(())
}

fn spawn_ui_http_server(
    listener: TcpListener,
    store: SessionStore,
    active_ingest: Arc<Mutex<Option<DualIngestPipeline>>>,
    audio_engine: Arc<Mutex<MultiTrackAudioEngine>>,
    active_control: Arc<Mutex<Option<ActiveControlState>>>,
    tcp_frames_received: Arc<AtomicU64>,
    diag_info: Arc<(Vec<String>, Option<String>, platform::PlatformDiagnostics)>,
) {
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let store_c = store.clone();
            let ingest_c = active_ingest.clone();
            let audio_c = audio_engine.clone();
            let control_c = active_control.clone();
            let tcp_frames_c = tcp_frames_received.clone();
            let diag_c = diag_info.clone();
            tokio::spawn(async move {
                let Some((method, path, body)) = read_http_request(&mut stream).await else {
                    return;
                };

                let (status, ctype, resp_body) = match (method.as_str(), path.as_str()) {
                    ("GET", "/") | ("GET", "/index.html") => {
                        ("200 OK", "text/html; charset=utf-8", UI_HTML.to_string())
                    }
                    ("GET", "/styles.css") => {
                        ("200 OK", "text/css; charset=utf-8", UI_CSS.to_string())
                    }
                    ("GET", "/app.js") => (
                        "200 OK",
                        "application/javascript; charset=utf-8",
                        UI_JS.to_string(),
                    ),
                    ("GET", "/api/state") => {
                        let snap = build_ui_snapshot(
                            &store_c,
                            &ingest_c,
                            &audio_c,
                            &control_c,
                            &tcp_frames_c,
                            &diag_c,
                        )
                        .await;
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string()),
                        )
                    }
                    ("POST", "/api/anticheat/ack") => {
                        let mut ctrl = control_c.lock().await;
                        if let Some(st) = ctrl.as_mut() {
                            st.bridge.acknowledge_anticheat();
                            ("200 OK", "application/json", r#"{"ok":true}"#.to_string())
                        } else {
                            (
                                "409 Conflict",
                                "application/json",
                                r#"{"error":"no active session"}"#.to_string(),
                            )
                        }
                    }
                    ("POST", "/api/control/test-tap") => {
                        let mut ctrl = control_c.lock().await;
                        if let Some(st) = ctrl.as_mut() {
                            let evt_down = ControlEventKind::Touch {
                                pointer_id: 2,
                                x_norm: 0.5,
                                y_norm: 0.5,
                                action: TouchAction::Down,
                            };
                            match st.bridge.send_command(evt_down) {
                                Ok(sanitized) => {
                                    st.control_seq += 1;
                                    let msg = SignalingMessage::Control {
                                        session_id: st.session_id.clone(),
                                        seq: st.control_seq,
                                        timestamp_us: now_us(),
                                        event: sanitized,
                                    };
                                    let _ = st.outbound_tx.try_send(OutboundFrame::Signal(msg));
                                    let evt_up = ControlEventKind::Touch {
                                        pointer_id: 2,
                                        x_norm: 0.5,
                                        y_norm: 0.5,
                                        action: TouchAction::Up,
                                    };
                                    if let Ok(sanitized_up) = st.bridge.send_command(evt_up) {
                                        st.control_seq += 1;
                                        let msg_up = SignalingMessage::Control {
                                            session_id: st.session_id.clone(),
                                            seq: st.control_seq,
                                            timestamp_us: now_us(),
                                            event: sanitized_up,
                                        };
                                        let _ =
                                            st.outbound_tx.try_send(OutboundFrame::Signal(msg_up));
                                    }
                                    ("200 OK", "application/json", r#"{"ok":true}"#.to_string())
                                }
                                Err(err) => (
                                    "403 Forbidden",
                                    "application/json",
                                    serde_json::to_string(&ErrorResp {
                                        error: err.to_string(),
                                    })
                                    .unwrap_or_default(),
                                ),
                            }
                        } else {
                            (
                                "409 Conflict",
                                "application/json",
                                r#"{"error":"no active session"}"#.to_string(),
                            )
                        }
                    }
                    ("POST", "/api/audio/route") => {
                        if let Ok(payload) = serde_json::from_str::<AudioRoutePayload>(&body) {
                            let track = match payload.track.as_str() {
                                "mic" => AudioTrackKind::Mic,
                                "alerts" => AudioTrackKind::Alerts,
                                _ => AudioTrackKind::Game,
                            };
                            audio_c
                                .lock()
                                .await
                                .assign_track_device(track, payload.device_id);
                            ("200 OK", "application/json", r#"{"ok":true}"#.to_string())
                        } else {
                            (
                                "400 Bad Request",
                                "application/json",
                                r#"{"error":"bad json"}"#.to_string(),
                            )
                        }
                    }
                    ("POST", "/api/session/disconnect") => {
                        let mut ctrl = control_c.lock().await;
                        if let Some(mut st) = ctrl.take() {
                            st.control_seq += 1;
                            let _ = st
                                .outbound_tx
                                .send(OutboundFrame::Signal(SignalingMessage::Disconnect {
                                    session_id: st.session_id.clone(),
                                    lease_token: st.lease_token.clone(),
                                    seq: st.control_seq,
                                    timestamp_ms: now_ms(),
                                    disconnect_reason: DisconnectReason::UserInitiated,
                                }))
                                .await;
                            let _ = store_c
                                .disconnect_explicit(&st.session_id, &st.lease_token)
                                .await;
                            *ingest_c.lock().await = None;
                            ("200 OK", "application/json", r#"{"ok":true}"#.to_string())
                        } else {
                            ("200 OK", "application/json", r#"{"ok":true}"#.to_string())
                        }
                    }
                    _ => ("404 Not Found", "text/plain", "Not Found".to_string()),
                };

                let http_resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(http_resp.as_bytes()).await;
            });
        }
    });
}

async fn build_ui_snapshot(
    store: &SessionStore,
    active_ingest: &Arc<Mutex<Option<DualIngestPipeline>>>,
    audio_engine: &Arc<Mutex<MultiTrackAudioEngine>>,
    active_control: &Arc<Mutex<Option<ActiveControlState>>>,
    tcp_frames_received: &Arc<AtomicU64>,
    diag_info: &(Vec<String>, Option<String>, platform::PlatformDiagnostics),
) -> UiStateSnapshot {
    let tcp_frames = tcp_frames_received.load(Ordering::Relaxed);
    let (session_id, frames_received, audio_game_packets, audio_mic_packets) = {
        let guard = active_ingest.lock().await;
        if let Some(p) = guard.as_ref() {
            (
                Some(p.session_id.clone()),
                p.frames_received.max(tcp_frames),
                p.audio_game_packets,
                p.audio_mic_packets,
            )
        } else {
            (None, 0, 0, 0)
        }
    };

    let state = if let Some(sid) = session_id.as_deref() {
        match store.get(sid).await.map(|r| r.state) {
            Some(SessionState::Active) => "Active",
            Some(SessionState::Reconnecting) => "Reconnecting (Hold)",
            Some(SessionState::Terminated) => "Terminated",
            _ => "Idle",
        }
    } else {
        "Idle"
    }
    .to_string();

    let (can_control, anticheat_acknowledged, control_dispatched, sleep_inhibit_active) = {
        let guard = active_control.lock().await;
        if let Some(c) = guard.as_ref() {
            (
                c.bridge.is_supported(),
                c.bridge.is_anticheat_acknowledged(),
                c.bridge.queued_count(),
                c.sleep_guard.is_active(),
            )
        } else {
            (false, false, 0, false)
        }
    };

    let audio_endpoints = audio_engine
        .lock()
        .await
        .output_devices()
        .unwrap_or_default()
        .into_iter()
        .map(|d| UiAudioEndpoint {
            id: d.id,
            label: d.label,
            is_default: d.is_default,
        })
        .collect();

    UiStateSnapshot {
        session_id,
        state,
        can_control,
        anticheat_acknowledged,
        control_dispatched,
        frames_received,
        audio_game_packets,
        audio_mic_packets,
        audio_endpoints,
        sleep_inhibit_active,
        lan_ips: diag_info.0.clone(),
        firewall_rule_present: diag_info.2.firewall_rule_present,
        firewall_hint: diag_info.2.firewall_hint.clone(),
        ap_isolation_warning: diag_info.1.clone(),
    }
}

fn spawn_udp_ingest_task(
    udp_sink: UdpSocket,
    active_ingest: Arc<Mutex<Option<DualIngestPipeline>>>,
    audio_engine: Arc<Mutex<MultiTrackAudioEngine>>,
    active_control: Arc<Mutex<Option<ActiveControlState>>>,
    latest_video_pts_us: Arc<AtomicU64>,
) {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut packet_count = 0u64;
        while let Ok((len, peer)) = udp_sink.recv_from(&mut buf).await {
            packet_count += 1;
            let (ingest_res, total_frames, idr_needed) = {
                let mut guard = active_ingest.lock().await;
                let Some(pipeline) = guard.as_mut() else {
                    if packet_count == 1 {
                        println!(
                            "[ingest-sink] received unattached UDP packet ({len} bytes) from {peer}"
                        );
                    }
                    continue;
                };
                let res = pipeline.push_datagram(&buf[..len]);
                let idr = pipeline.reassembler.take_idr_request();
                (res, pipeline.frames_received, idr)
            };

            if idr_needed {
                if let Some(ctrl) = active_control.lock().await.as_ref() {
                    let _ = ctrl.outbound_tx.try_send(OutboundFrame::Signal(
                        SignalingMessage::ReconnectAck {
                            session_id: ctrl.session_id.clone(),
                            seq: 0,
                            timestamp_ms: now_ms(),
                            idr_requested: true,
                        },
                    ));
                }
            }

            match ingest_res {
                Ok(IngestOutput::VideoFrame(frame_id)) => {
                    if frame_id == 1 || frame_id.is_multiple_of(120) {
                        println!(
                            "[ingest] reassembled video frame #{frame_id} from {peer} (total_frames={total_frames})"
                        );
                    }
                }
                Ok(IngestOutput::AudioFrame(pkt)) => {
                    let mut audio = audio_engine.lock().await;
                    let vpts = latest_video_pts_us.load(Ordering::Relaxed);
                    if vpts > 0 {
                        audio.update_video_pts(vpts);
                    }
                    if let Ok(decision) = audio.push_track_pcm(
                        pkt.track,
                        pkt.pts_us,
                        pkt.sample_rate_hz,
                        pkt.channels,
                        &pkt.pcm_i16_le,
                    ) {
                        if pkt.seq == 1 || pkt.seq.is_multiple_of(1200) {
                            println!(
                                "[audio] routed {:?} packet #{} ({}Hz, {}ch, {}B, sync={:?})",
                                pkt.track,
                                pkt.seq,
                                pkt.sample_rate_hz,
                                pkt.channels,
                                pkt.pcm_i16_le.len(),
                                decision
                            );
                        }
                    }
                }
                Ok(IngestOutput::Incomplete) => {}
                Err(err) => {
                    if packet_count <= 5 {
                        eprintln!("[ingest][warn] chunk ignored from {peer}: {err}");
                    }
                }
            }
        }
    });
}

fn spawn_frame_pacer_task(
    active_ingest: Arc<Mutex<Option<DualIngestPipeline>>>,
    frame_notifier: Option<FrameNotifier>,
    latest_video_pts_us: Arc<AtomicU64>,
) {
    tokio::spawn(async move {
        let interval_ns = 1_000_000_000 / u64::from(TARGET_FPS);
        let mut ticker = tokio::time::interval(Duration::from_nanos(interval_ns));
        let mut decoder: Option<Box<dyn HardwareVideoDecoder>> = if frame_notifier.is_some() {
            match create_hardware_decoder(VideoCodec::H264) {
                Ok(d) => Some(d),
                Err(err) => {
                    eprintln!("[decode][warn] hardware decoder unavailable: {err}");
                    None
                }
            }
        } else {
            None
        };

        loop {
            ticker.tick().await;
            let maybe_frame = {
                let mut guard = active_ingest.lock().await;
                guard
                    .as_mut()
                    .and_then(|p| p.jitter_buffer.pop_if_due(Instant::now()))
            };

            if let Some(encoded) = maybe_frame {
                latest_video_pts_us.store(encoded.pts_us, Ordering::Relaxed);
                let nal = inspect_h264_annex_b(&encoded.payload);
                if encoded.frame_id == 1 || encoded.frame_id.is_multiple_of(300) {
                    println!(
                        "[decode] paced frame #{} (nals={}, sps={}, pps={}, idr={})",
                        encoded.frame_id,
                        nal.nal_count,
                        nal.has_h264_sps,
                        nal.has_h264_pps,
                        nal.has_h264_idr
                    );
                }
                if let (Some(dec), Some(notifier)) = (decoder.as_mut(), frame_notifier.as_ref()) {
                    if let Ok(Some(decoded)) =
                        dec.decode(&encoded.payload, encoded.pts_us, encoded.codec)
                    {
                        notifier.push(decoded);
                    }
                }
            }
        }
    });
}

fn spawn_tcp_video_decoder_thread(
    std_stream: std::net::TcpStream,
    leftover: Vec<u8>,
    peer: SocketAddr,
    frame_notifier: Option<FrameNotifier>,
    tcp_frames_received: Arc<AtomicU64>,
    latest_video_pts_us: Arc<AtomicU64>,
) {
    let _ = std::thread::Builder::new()
        .name("sd-tcp-video-decode".to_string())
        .spawn(move || {
            if let Err(err) = std_stream.set_nonblocking(false) {
                eprintln!("[tcp-video][{peer}] set_nonblocking failed: {err}");
                return;
            }
            let _ = std_stream.set_nodelay(true);
            let _ = std_stream.set_read_timeout(Some(Duration::from_secs(15)));
            let _ = socket2::SockRef::from(&std_stream).set_recv_buffer_size(4 * 1024 * 1024);

            let mut decoder = match create_hardware_decoder(VideoCodec::H264) {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("[tcp-video][{peer}] hardware decoder unavailable: {err}");
                    return;
                }
            };

            println!("[tcp-video][{peer}] SDMEDIA1 stream attached (dedicated OS decode thread)");
            let mut stream_reader = Read::chain(Cursor::new(leftover), std_stream);
            let mut header = [0u8; 13];
            let mut payload = Vec::with_capacity(256 * 1024);
            let mut frame_count: u64 = 0;

            loop {
                if let Err(err) = stream_reader.read_exact(&mut header) {
                    if err.kind() != std::io::ErrorKind::UnexpectedEof {
                        eprintln!("[tcp-video][{peer}] read header closed: {err}");
                    } else {
                        println!("[tcp-video][{peer}] SDMEDIA1 stream closed cleanly");
                    }
                    break;
                }
                let len =
                    u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
                if len == 0 || len > 8 * 1024 * 1024 {
                    eprintln!("[tcp-video][{peer}] invalid frame length {len}");
                    break;
                }
                let flags = header[4];
                let pts_us = u64::from_be_bytes([
                    header[5], header[6], header[7], header[8], header[9], header[10], header[11],
                    header[12],
                ]);

                payload.resize(len, 0);
                if let Err(err) = stream_reader.read_exact(&mut payload) {
                    eprintln!("[tcp-video][{peer}] read payload closed: {err}");
                    break;
                }

                frame_count += 1;
                tcp_frames_received.fetch_add(1, Ordering::Relaxed);
                latest_video_pts_us.store(pts_us, Ordering::Relaxed);

                let is_key = (flags & 0b001) != 0;
                if frame_count == 1 || frame_count.is_multiple_of(300) {
                    let nal = inspect_h264_annex_b(&payload);
                    println!(
                        "[tcp-video][{peer}] frame #{frame_count} ({len}B, key={is_key}, sps={}, pps={}, idr={})",
                        nal.has_h264_sps, nal.has_h264_pps, nal.has_h264_idr
                    );
                }

                if let Ok(Some(decoded)) = decoder.decode(&payload, pts_us, VideoCodec::H264) {
                    if let Some(notifier) = frame_notifier.as_ref() {
                        notifier.push(decoded);
                    }
                }
            }
        });
}

fn spawn_cast_input_forwarder(
    input_rx: std::sync::mpsc::Receiver<CastInputEvent>,
    active_control: Arc<Mutex<Option<ActiveControlState>>>,
) {
    let handle = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("sd-cast-input".to_string())
        .spawn(move || {
            while let Ok(evt) = input_rx.recv() {
                handle.block_on(async {
                    let mut ctrl = active_control.lock().await;
                    let Some(st) = ctrl.as_mut() else {
                        return;
                    };
                    if !st.bridge.is_supported() {
                        return;
                    }
                    if !st.bridge.is_anticheat_acknowledged() {
                        // User already confirmed Anti-Cheat prompt on Android before connecting;
                        // interacting inside the desktop cast window enables input routing cleanly.
                        st.bridge.acknowledge_anticheat();
                        println!(
                            "[control] PC->Mobile window input active for {}",
                            st.session_id
                        );
                    }
                    let kind = match evt {
                        CastInputEvent::Touch {
                            pointer_id,
                            x_norm,
                            y_norm,
                            phase,
                        } => ControlEventKind::Touch {
                            pointer_id,
                            x_norm,
                            y_norm,
                            action: match phase {
                                CastTouchPhase::Down => TouchAction::Down,
                                CastTouchPhase::Move => TouchAction::Move,
                                CastTouchPhase::Up => TouchAction::Up,
                            },
                        },
                        CastInputEvent::AndroidKey { keycode, pressed } => {
                            ControlEventKind::Key { keycode, pressed }
                        }
                    };
                    if let Ok(sanitized) = st.bridge.send_command(kind) {
                        st.control_seq += 1;
                        let msg = SignalingMessage::Control {
                            session_id: st.session_id.clone(),
                            seq: st.control_seq,
                            timestamp_us: now_us(),
                            event: sanitized,
                        };
                        let _ = st.outbound_tx.try_send(OutboundFrame::Signal(msg));
                    }
                });
            }
        })
        .ok();
}

fn spawn_heartbeat_sweeper(store: SessionStore) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(2_500));
        loop {
            interval.tick().await;
            let moved = store.sweep_missed_heartbeats(Instant::now()).await;
            for sid in moved {
                println!("[session][{sid}] heartbeat missed -> Reconnecting (Hold)");
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    store: SessionStore,
    active_ingest: Arc<Mutex<Option<DualIngestPipeline>>>,
    audio_engine: Arc<Mutex<MultiTrackAudioEngine>>,
    active_control: Arc<Mutex<Option<ActiveControlState>>>,
    host_info: HostInfo,
    media_udp_port: u16,
    frame_notifier: Option<FrameNotifier>,
    tcp_frames_received: Arc<AtomicU64>,
    latest_video_pts_us: Arc<AtomicU64>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let Some(first_line) = read_bounded_line(&mut reader).await? else {
        return Ok(());
    };

    if first_line == "SDMEDIA1" {
        let leftover = reader.buffer().to_vec();
        let read_half = reader.into_inner();
        let tokio_stream = read_half.reunite(write_half)?;
        let std_stream = tokio_stream.into_std()?;
        spawn_tcp_video_decoder_thread(
            std_stream,
            leftover,
            peer,
            frame_notifier,
            tcp_frames_received,
            latest_video_pts_us,
        );
        return Ok(());
    }

    let (out_tx, mut out_rx) = tokio_mpsc::channel::<OutboundFrame>(64);

    let writer_handle = tokio::spawn(async move {
        let mut w = write_half;
        while let Some(frame) = out_rx.recv().await {
            let res = match frame {
                OutboundFrame::Handshake(resp) => write_json_line(&mut w, &resp).await,
                OutboundFrame::Signal(sig) => write_json_line(&mut w, &sig).await,
            };
            if res.is_err() {
                break;
            }
        }
    });

    let mut attached: Option<(String, u64)> = None;
    let mut explicit_disconnect = false;
    let mut pending_first_line = Some(first_line);

    loop {
        let line = if let Some(first) = pending_first_line.take() {
            first
        } else {
            let Some(next) = read_bounded_line(&mut reader).await? else {
                break;
            };
            next
        };

        if attached.is_none() {
            if let Ok(req) = serde_json::from_str::<HandshakeRequest>(&line) {
                let (resp, conn_gen) = store
                    .create_session(&req, host_info.clone(), media_udp_port)
                    .await?;
                tcp_frames_received.store(0, Ordering::Relaxed);
                latest_video_pts_us.store(0, Ordering::Relaxed);
                let pipeline = DualIngestPipeline::for_session(&resp);
                let bridge = create_control_bridge(&resp)?;
                println!(
                    "[handshake][{peer}] session={} mode={} ingest_role={:?} control={} keymap={} anticheat_warn={}",
                    resp.session_id,
                    resp.negotiated_mode.badge_label(),
                    pipeline.role,
                    resp.capabilities.control,
                    resp.capabilities.keymap,
                    resp.show_anticheat_warning
                );
                *active_ingest.lock().await = Some(pipeline);
                *active_control.lock().await = Some(ActiveControlState {
                    session_id: resp.session_id.clone(),
                    lease_token: resp.lease_token.clone(),
                    bridge,
                    outbound_tx: out_tx.clone(),
                    control_seq: 0,
                    sleep_guard: platform::acquire_sleep_inhibit(),
                });
                let _ = audio_engine.lock().await.push_alert_chime();
                attached = Some((resp.session_id.clone(), conn_gen));
                let _ = out_tx.send(OutboundFrame::Handshake(resp)).await;
                continue;
            }
        }

        let msg: SignalingMessage = serde_json::from_str(&line)?;
        match msg {
            SignalingMessage::ReconnectRequest {
                session_id,
                lease_token,
                seq,
                last_acked_media_seq,
                timestamp_ms,
            } => {
                let (ack, new_gen) = store
                    .reattach(
                        &session_id,
                        &lease_token,
                        seq,
                        last_acked_media_seq,
                        timestamp_ms,
                    )
                    .await?;
                println!(
                    "[reconnect][{peer}] session={session_id} reattached (conn_gen={new_gen})"
                );
                if let Some(ctrl) = active_control.lock().await.as_mut() {
                    if ctrl.session_id == session_id {
                        ctrl.outbound_tx = out_tx.clone();
                    }
                }
                let _ = audio_engine.lock().await.push_alert_chime();
                attached = Some((session_id, new_gen));
                let _ = out_tx.send(OutboundFrame::Signal(ack)).await;
            }
            SignalingMessage::Ping {
                session_id,
                seq,
                timestamp_ms,
            } => {
                let pong = store
                    .record_heartbeat(&session_id, seq, timestamp_ms)
                    .await?;
                let _ = out_tx.send(OutboundFrame::Signal(pong)).await;
            }
            SignalingMessage::Disconnect {
                session_id,
                lease_token,
                ..
            } => {
                store.disconnect_explicit(&session_id, &lease_token).await?;
                let mut guard = active_ingest.lock().await;
                if guard.as_ref().is_some_and(|p| p.session_id == session_id) {
                    *guard = None;
                }
                let mut cguard = active_control.lock().await;
                if cguard.as_ref().is_some_and(|c| c.session_id == session_id) {
                    *cguard = None;
                }
                let _ = audio_engine.lock().await.push_alert_chime();
                println!("[disconnect][{peer}] session={session_id} explicitly terminated");
                explicit_disconnect = true;
                break;
            }
            SignalingMessage::Control { .. }
            | SignalingMessage::Pong { .. }
            | SignalingMessage::ReconnectAck { .. } => {}
        }
    }

    if !explicit_disconnect {
        if let Some((session_id, conn_gen)) = attached {
            if store.mark_transport_dropped(&session_id, conn_gen).await {
                println!(
                    "[session][{session_id}] transport dropped -> holding session for silent reattach"
                );
            }
        }
    }

    writer_handle.abort();
    Ok(())
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
    let mut buf = Vec::new();
    let n = reader.read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_SIGNALING_FRAME_BYTES {
        return Err(format!("signaling line exceeds {MAX_SIGNALING_FRAME_BYTES} bytes").into());
    }
    let line = String::from_utf8(buf)?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

async fn write_json_line<W: AsyncWriteExt + Unpin, T: serde::Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 16_384 {
            return None;
        }
    }

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let content_len = lines
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
        .min(64 * 1024);

    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_end = (header_end + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[header_end..body_end]).to_string();
    Some((method, path, body))
}
