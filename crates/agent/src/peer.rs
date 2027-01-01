//! The WebRTC connection to one viewer: one video track, three channels, and what comes back.

use crate::{codec, network::Network, tls, video::Delivery};
use proto::{IceServer, access::without_proof};
use rtc::{
    interceptor::{
        Attribute, BandwidthEstimator, CongestionControlBuilder, Gcc, Interceptor,
        NackResponderBuilder, Packet, PacketReport, Registry, SenderReportBuilder, Slot,
        StreamInfo, TaggedPacket, TwccSenderBuilder,
    },
    media_stream::MediaStreamTrack,
    peer_connection::{
        configuration::{
            RTCConfigurationBuilder, media_engine::MediaEngine,
            setting_engine::SettingEngineBuilder,
        },
        sdp::RTCSessionDescription,
        transport::{RTCIceCandidateInit, RTCIceServer},
    },
    rtcp::{
        payload_feedbacks::{
            full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
            receiver_estimated_maximum_bitrate::ReceiverEstimatedMaximumBitrate,
        },
        receiver_report::ReceiverReport,
        reception_report::ReceptionReport,
    },
    rtp_transceiver::{
        RTCRtpTransceiverDirection, RTCRtpTransceiverInit,
        rtp_sender::{
            RTCPFeedback, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
            RTCRtpHeaderExtensionCapability, RtpCodecKind,
        },
    },
    sansio::Protocol,
    shared::error::Error as RtcError,
};
use rustls::ClientConfig;
use source::Codec;
use std::{
    collections::VecDeque,
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::mpsc, task::JoinSet};
use webrtc::{
    data_channel::{DataChannel, DataChannelEvent},
    error::{Error, Result},
    media_stream::track_local::{TrackLocal, TrackLocalEvent, static_rtp::TrackLocalStaticRTP},
    peer_connection::{
        PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceCandidateType,
        RTCIceGatheringState, RTCPeerConnectionIceErrorEvent, RTCPeerConnectionIceEvent,
        RTCPeerConnectionState, crypto::providers::AwsLcRsProvider,
    },
};

const STREAM: &str = "unifi-remote-desktop";
const VIDEO: &str = "video";
/// The names of the offer's two sections, in order. The library numbers them and ignores the
/// setting that should name them, so names and numbers are exchanged on the way out and in.
const SECTIONS: [&str; 2] = [VIDEO, "data"];
/// Packets kept to send again when the viewer misses one.
const RESEND: u16 = 1024;

const PLAYOUT_DELAY: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
const TRANSPORT_CC: &str =
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";
/// Bits per second between which arrival times may lead the rate.
const FIRST_ESTIMATE: f64 = 4_000_000.0;
const LEAST_ESTIMATE: f64 = 200_000.0;
const MOST_ESTIMATE: f64 = 50_000_000.0;

/// How the offer differs from the plainest one. An answer that leaves an extension out turns it off.
#[derive(Clone, Copy, Debug, Default)]
pub struct Extras {
    pub format_line: bool,
    pub playout_delay: bool,
    pub arrival_estimate: bool,
}

/// What the connection is for. The two protocols differ in their channels and in how they describe the
/// video.
#[derive(Clone, Copy, Debug)]
pub enum Purpose {
    RemoteDesktop(Extras),
    /// Sharing a screen that a person agreed to show. It has no clipboard.
    #[cfg(any(target_os = "linux", test))]
    ScreenSharing,
}

impl Purpose {
    fn extras(self) -> Extras {
        match self {
            Self::RemoteDesktop(extras) => extras,
            #[cfg(any(target_os = "linux", test))]
            Self::ScreenSharing => Extras::default(),
        }
    }

    /// In the order of [`Channel`].
    fn labels(self) -> &'static [(Channel, &'static str)] {
        match self {
            Self::RemoteDesktop(_) => &[
                (Channel::Control, "control"),
                (Channel::Input, "input"),
                (Channel::Clipboard, "clipboard"),
            ],
            #[cfg(any(target_os = "linux", test))]
            Self::ScreenSharing => &[
                (Channel::Control, "control"),
                (Channel::Input, "controlInput"),
            ],
        }
    }

    fn describe(self, codec: Codec) -> RTCRtpCodecParameters {
        match self {
            Self::RemoteDesktop(extras) => codec::parameters(codec, extras.format_line),
            #[cfg(any(target_os = "linux", test))]
            Self::ScreenSharing => codec::for_screen_sharing(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Control,
    Input,
    Clipboard,
}

#[derive(Debug)]
pub enum PeerEvent {
    Candidate {
        candidate: String,
        mid: String,
    },
    Connected,
    /// Nothing arrives at the moment. `Connected` or `Lost` follows.
    Interrupted,
    Lost,
    Opened(Channel),
    Text(Channel, String),
    /// Something that is not text, or a broken channel, or its end.
    Closed(Channel),
    KeyframeWanted,
    /// Replaying missing packets would crowd out current video and input.
    RepairOverload,
    /// The share of packets lost since the last report, and the time there and back.
    Report {
        lost: f64,
        round_trip: Option<Duration>,
    },
    /// What the browser believes the network carries.
    Estimate(u32),
    /// What the arrival times of our packets say it carries.
    Measured(u32),
}

pub struct Peer {
    connection: Arc<dyn PeerConnection>,
    pub track: Arc<TrackLocalStaticRTP>,
    pub ssrc: u32,
    pub delivery: Arc<Delivery>,
    channels: Vec<Arc<dyn DataChannel>>,
    /// Channel and feedback readers and TURN tunnels. They end with the peer.
    _tasks: JoinSet<()>,
}

impl Peer {
    pub async fn new(
        servers: &[IceServer],
        codecs: &[Codec],
        purpose: Purpose,
        tls: &Arc<ClientConfig>,
        events: mpsc::Sender<PeerEvent>,
    ) -> Result<Self> {
        let extras = purpose.extras();
        let mut tasks = JoinSet::new();
        let mut media = MediaEngine::default();
        let mut offered = Vec::new();
        for codec in codecs {
            let mut parameters = purpose.describe(*codec);
            if extras.arrival_estimate {
                parameters.rtp_codec.rtcp_feedback.push(RTCPFeedback {
                    typ: "transport-cc".into(),
                    parameter: String::new(),
                });
            }
            media.register_codec(parameters.clone(), RtpCodecKind::Video)?;
            offered.push(parameters);
        }
        let delivery = Arc::new(Delivery::default());
        let mut registry = Registry::new()
            .with(
                Slot::NackResponder,
                NackResponderBuilder::new().with_size(RESEND).build(),
            )
            .with(Slot::SenderReport, SenderReportBuilder::new().build())
            // Below the NACK responder, so resends pass here as well as original packets.
            .with(
                Slot::Pacer,
                Feedback::new(events.clone(), Arc::clone(&delivery)),
            );
        let mut extend = |uri: &str| {
            let uri = uri.to_owned();
            let extension = RTCRtpHeaderExtensionCapability { uri };
            let direction = Some(RTCRtpTransceiverDirection::Sendonly);
            media.register_header_extension(extension, RtpCodecKind::Video, direction)
        };
        if extras.playout_delay {
            extend(PLAYOUT_DELAY)?;
        }
        if extras.arrival_estimate {
            extend(TRANSPORT_CC)?;
            let estimator = Estimator {
                gcc: Gcc::new(FIRST_ESTIMATE, LEAST_ESTIMATE, MOST_ESTIMATE),
                told: 0.0,
                events: events.clone(),
            };
            registry = registry
                .with(Slot::TwccSender, TwccSenderBuilder::new().build())
                .with(
                    Slot::CongestionControl,
                    CongestionControlBuilder::new(estimator).build(),
                );
        }
        let settings = SettingEngineBuilder::new()
            .with_crypto_provider(Arc::new(AwsLcRsProvider::new()))
            .build();
        let configuration = RTCConfigurationBuilder::new()
            .with_ice_servers(ice_servers(&mut tasks, servers, tls).await)
            .build();
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(configuration)
                .with_media_engine(media)
                .with_setting_engine(settings)
                .with_interceptor_registry(registry)
                .with_runtime(Arc::new(Network))
                .with_handler(Arc::new(Handler {
                    events: events.clone(),
                    needs_relay: AtomicBool::new(has_relay(servers)),
                }))
                .with_udp_addrs(any_addresses())
                .build()
                .await?,
        );

        let ssrc = random_u32()?;
        let encodings = codecs
            .iter()
            .take(1)
            .map(|codec| RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                active: true,
                codec: purpose.describe(*codec).rtp_codec,
                ..Default::default()
            })
            .collect();
        let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            STREAM.into(),
            VIDEO.into(),
            VIDEO.into(),
            RtpCodecKind::Video,
            encodings,
        )));
        let transceiver = connection
            .add_transceiver_from_track(
                Arc::clone(&track) as Arc<dyn TrackLocal>,
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Sendonly,
                    streams: vec![STREAM.into()],
                    ..Default::default()
                }),
            )
            .await?;
        // The track names one codec, and without this the offer would hold only that one.
        transceiver.set_codec_preferences(offered).await?;
        tasks.spawn(read_feedback(
            Arc::clone(&track),
            ssrc,
            Arc::clone(&delivery),
            events.clone(),
        ));

        let mut channels = Vec::new();
        for (channel, label) in purpose.labels() {
            // Reliable and ordered, which is the default.
            let open = connection.create_data_channel(label, None).await?;
            tasks.spawn(read_channel(*channel, Arc::clone(&open), events.clone()));
            channels.push(open);
        }
        Ok(Self {
            connection,
            track,
            ssrc,
            delivery,
            channels,
            _tasks: tasks,
        })
    }

    /// Makes the offer and starts looking for ways to connect.
    pub async fn offer(&self) -> Result<String> {
        let offer = self.connection.create_offer(None).await?;
        let sdp = rename_sections(&offer.sdp, name_of);
        self.connection.set_local_description(offer).await?;
        Ok(sdp)
    }

    /// Takes the answer and gives the codecs it kept with their payload types, best first.
    pub async fn answer(&self, sdp: &str) -> Result<Vec<(Codec, u8)>> {
        let answer =
            RTCSessionDescription::answer(rename_sections(&without_proof(sdp), number_of))?;
        self.connection.set_remote_description(answer).await?;
        let kept = kept(sdp);
        if kept.is_empty() {
            return Err(Error::ErrCodecNotFound);
        }
        Ok(kept)
    }

    pub async fn candidate(&self, candidate: String, mid: String) -> Result<()> {
        self.connection
            .add_ice_candidate(RTCIceCandidateInit {
                candidate,
                sdp_mid: Some(number_of(&mid)),
                ..Default::default()
            })
            .await
    }

    pub async fn send(&self, channel: Channel, text: &str) -> Result<()> {
        self.channels[channel as usize].send_text(text).await
    }

    /// Before the first picture, the connectivity checks are the only timing evidence.
    pub async fn initially_pace(&self) -> bool {
        let rtt = self.initial_rtt().await;
        log::debug!("initial video round trip: {rtt:?}");
        rtt.is_some_and(|trip| trip >= Duration::from_millis(20))
    }

    async fn initial_rtt(&self) -> Option<Duration> {
        use rtc::statistics::{StatsSelector, report::RTCStatsReportEntry};
        let stats = self
            .connection
            .get_stats(Instant::now(), StatsSelector::None)
            .await;
        stats.iter().find_map(|entry| match entry {
            RTCStatsReportEntry::IceCandidatePair(pair)
                if pair.nominated && pair.current_round_trip_time > 0.0 =>
            {
                Duration::try_from_secs_f64(pair.current_round_trip_time).ok()
            }
            _ => None,
        })
    }

    /// Where the viewer is, as far as the connection knows: itself, or the relay it comes through.
    #[cfg(any(target_os = "linux", test))]
    pub async fn viewer_address(&self) -> Option<String> {
        let transport = self.connection.sctp().await?.transport().ice_transport();
        let pair = transport.get_selected_candidate_pair().await.ok()??;
        Some(pair.remote().address.clone())
    }

    pub async fn close(&self) -> Result<()> {
        self.connection.close().await
    }
}

/// The codecs an answer keeps for the video, in its order, which is the viewer's preference. The
/// library's own list does not keep that order.
fn kept(answer: &str) -> Vec<(Codec, u8)> {
    let mut words = answer
        .lines()
        .find_map(|line| line.strip_prefix("m=video "))
        .unwrap_or_default()
        .split_ascii_whitespace();
    // A port of 0 refuses the video. The protocol follows it, then the payload types.
    if words.next().is_none_or(|port| port == "0") {
        return Vec::new();
    }
    words
        .skip(1)
        .filter_map(|word| {
            let number = word.parse().ok()?;
            Some((codec::from_payload_type(number)?, number))
        })
        .collect()
}

fn name_of(number: &str) -> String {
    let section = number.parse().ok().and_then(|n: usize| SECTIONS.get(n));
    section.map_or(number, |name| name).into()
}

fn number_of(name: &str) -> String {
    let section = SECTIONS.iter().position(|section| *section == name);
    section.map_or(name.into(), |number| number.to_string())
}

/// Changes the section names of a description where they are defined and where they are grouped.
fn rename_sections(sdp: &str, rename: fn(&str) -> String) -> String {
    let mut out = String::with_capacity(sdp.len() + 32);
    for line in sdp.lines() {
        if let Some(name) = line.strip_prefix("a=mid:") {
            out += "a=mid:";
            out += &rename(name);
        } else if let Some(names) = line.strip_prefix("a=group:BUNDLE") {
            out += "a=group:BUNDLE";
            for name in names.split_whitespace() {
                out.push(' ');
                out += &rename(name);
            }
        } else {
            out += line;
        }
        out += "\r\n";
    }
    out
}

fn random_u32() -> Result<u32> {
    let mut bytes = [0; 4];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| Error::Other("no random numbers".into()))?;
    // Zero means "none" in places.
    Ok(u32::from_be_bytes(bytes).max(1))
}

/// Every address of this machine, in the families it has.
pub fn any_addresses() -> Vec<SocketAddr> {
    let v4 = SocketAddr::from(([0, 0, 0, 0], 0));
    let v6 = SocketAddr::from(([0; 16], 0));
    let mut addresses = vec![v4];
    if UdpSocket::bind(v6).is_ok() {
        addresses.push(v6);
    }
    addresses
}

/// The most the protocol allows of one session's servers, and of each server's addresses.
const MOST_SERVERS: usize = 8;

/// The servers as the WebRTC library can use them.
pub async fn ice_servers(
    tasks: &mut JoinSet<()>,
    servers: &[IceServer],
    tls: &Arc<ClientConfig>,
) -> Vec<RTCIceServer> {
    let mut usable = Vec::new();
    for server in servers.iter().take(MOST_SERVERS) {
        let mut urls = Vec::new();
        for url in server.urls.iter().take(MOST_SERVERS) {
            match url.split_once(':') {
                Some(("stun" | "turn", _)) => urls.push(url.clone()),
                Some(("turns", rest)) => match secure_turn(rest) {
                    Some((host, port)) => {
                        match tls::tunnel(tasks, Arc::clone(tls), host, port).await {
                            Ok(near) => urls.push(format!("turn:{near}?transport=tcp")),
                            Err(error) => log::warn!("TURN over TLS: {error}"),
                        }
                    }
                    None => log::warn!("a turns: server this agent cannot use"),
                },
                _ => log::warn!("an ICE server of an unknown kind"),
            }
        }
        if !urls.is_empty() {
            usable.push(RTCIceServer {
                urls,
                username: server.username.clone().unwrap_or_default(),
                credential: server.credential.clone().map(|c| c.0).unwrap_or_default(),
            });
        }
    }
    usable
}

/// Host and port of `host[:port][?transport=tcp]`.
fn secure_turn(rest: &str) -> Option<(&str, u16)> {
    const PORT: u16 = 5349;
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    if !matches!(query, "" | "transport=tcp") {
        return None;
    }
    match address.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !port.ends_with(']') => {
            Some((host, port.parse().ok()?))
        }
        _ if address.is_empty() => None,
        _ => Some((address, PORT)),
    }
}

fn has_relay(servers: &[IceServer]) -> bool {
    let mut urls = servers.iter().flat_map(|server| &server.urls);
    urls.any(|url| url.starts_with("turn"))
}

struct Handler {
    events: mpsc::Sender<PeerEvent>,
    /// Relay servers were given and none has answered with an address of ours yet.
    needs_relay: AtomicBool,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if event.candidate.typ == RTCIceCandidateType::Relay {
            self.needs_relay.store(false, Ordering::Relaxed);
        }
        match event.candidate.to_json() {
            Ok(init) if !init.candidate.is_empty() => {
                let mid = init.sdp_mid.as_deref().filter(|mid| !mid.is_empty());
                let candidate = PeerEvent::Candidate {
                    candidate: init.candidate,
                    // All of them are for the one transport, which the first section stands for.
                    mid: name_of(mid.unwrap_or("0")),
                };
                let _ = self.events.send(candidate).await;
            }
            Ok(_) => {}
            Err(error) => log::warn!("a local ICE candidate: {error}"),
        }
    }

    async fn on_ice_candidate_error(&self, event: RTCPeerConnectionIceErrorEvent) {
        log::debug!("{}: {}", event.url, event.error_text);
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        // One address of this computer that cannot reach a relay is normal. This is not.
        if state == RTCIceGatheringState::Complete && self.needs_relay.load(Ordering::Relaxed) {
            log::warn!("no relay server can be reached, so only a direct connection can work");
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let event = match state {
            RTCPeerConnectionState::Connected => PeerEvent::Connected,
            RTCPeerConnectionState::Disconnected => PeerEvent::Interrupted,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => PeerEvent::Lost,
            _ => return,
        };
        let _ = self.events.send(event).await;
    }

    /// The viewer has no channels of its own to open.
    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        if let Err(error) = channel.close().await {
            log::debug!("closing a channel the viewer opened: {error}");
        }
    }
}

async fn read_channel(
    channel: Channel,
    open: Arc<dyn DataChannel>,
    events: mpsc::Sender<PeerEvent>,
) {
    while let Some(event) = open.poll().await {
        let event = match event {
            DataChannelEvent::OnOpen => PeerEvent::Opened(channel),
            DataChannelEvent::OnMessage(message) if message.is_string => {
                match String::from_utf8(message.data.into()) {
                    Ok(text) => PeerEvent::Text(channel, text),
                    Err(_) => break,
                }
            }
            DataChannelEvent::OnMessage(_) | DataChannelEvent::OnClose => break,
            _ => continue,
        };
        if events.send(event).await.is_err() {
            return;
        }
    }
    let _ = events.send(PeerEvent::Closed(channel)).await;
}

async fn read_feedback(
    track: Arc<TrackLocalStaticRTP>,
    ssrc: u32,
    delivery: Arc<Delivery>,
    events: mpsc::Sender<PeerEvent>,
) {
    let clock = Clock::start();
    // The track gives nothing until the answer has bound it to the connection.
    loop {
        let Some(TrackLocalEvent::OnRtcpPacket(packets)) = track.poll().await else {
            if events.is_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        for packet in packets {
            let packet = packet.as_any();
            let event = if packet.is::<PictureLossIndication>()
                && delivery.is_complete(tokio::time::Instant::now())
            {
                log::debug!("no keyframe: the screen is still and the viewer has all of it");
                continue;
            } else if packet.is::<PictureLossIndication>() || packet.is::<FullIntraRequest>() {
                PeerEvent::KeyframeWanted
            } else if let Some(remb) = packet.downcast_ref::<ReceiverEstimatedMaximumBitrate>() {
                PeerEvent::Estimate(remb.bitrate as u32)
            } else if let Some(report) = packet
                .downcast_ref::<ReceiverReport>()
                .and_then(|report| report.reports.iter().find(|r| r.ssrc == ssrc))
            {
                delivery.reported(report.last_sequence_number, report.fraction_lost);
                PeerEvent::Report {
                    lost: f64::from(report.fraction_lost) / 256.0,
                    round_trip: clock.round_trip(report),
                }
            } else {
                continue;
            };
            if events.send(event).await.is_err() {
                return;
            }
        }
    }
}

/// The clock of our sender reports: the time of day when the connection began, and steady after that.
struct Clock {
    began: Duration,
    since: Instant,
}

impl Clock {
    fn start() -> Self {
        Self {
            began: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
            since: Instant::now(),
        }
    }

    /// The middle 32 bits of the NTP time now, in units of 1/65536 of a second. The seconds from
    /// 1900 to 1970 drop out of the difference this is used for only when they are added here too.
    fn now(&self) -> u32 {
        const TO_1970: u64 = 2_208_988_800;
        let now = self.began + self.since.elapsed();
        let seconds = now.as_secs() + TO_1970;
        let fraction = (u64::from(now.subsec_nanos()) << 16) / 1_000_000_000;
        ((seconds << 16) | fraction) as u32
    }

    /// RFC 3550: now, less when our report left, less how long the viewer kept it.
    fn round_trip(&self, report: &ReceptionReport) -> Option<Duration> {
        if report.last_sender_report == 0 {
            return None;
        }
        let units = self
            .now()
            .wrapping_sub(report.last_sender_report)
            .wrapping_sub(report.delay);
        // Clocks that disagree by a little can give less than nothing, which wraps.
        let passed = Duration::from_secs_f64(f64::from(units) / 65536.0);
        (passed < Duration::from_secs(60)).then_some(passed)
    }
}

/// The library's estimate from arrival times, told to the session when it changes.
struct Estimator {
    gcc: Gcc,
    told: f64,
    events: mpsc::Sender<PeerEvent>,
}

impl BandwidthEstimator for Estimator {
    fn on_reports(&mut self, now: Instant, reports: &[PacketReport]) {
        self.gcc.on_reports(now, reports);
        let estimate = self.gcc.target_bitrate();
        if (estimate - self.told).abs() < self.told / 50.0 {
            return;
        }
        // A session too busy to hear this one hears the next.
        if self
            .events
            .try_send(PeerEvent::Measured(estimate as u32))
            .is_ok()
        {
            self.told = estimate;
        }
    }

    fn target_bitrate(&self) -> f64 {
        self.gcc.target_bitrate()
    }

    fn handle_timeout(&mut self, now: Instant) {
        self.gcc.handle_timeout(now);
    }

    fn poll_timeout(&self) -> Option<Instant> {
        self.gcc.poll_timeout()
    }
}

/// Pass RTCP up to the session. On the way out, limit retransmissions as well: the
/// library can otherwise repeat a full send buffer at once, outside our video pacer.
struct Feedback {
    reads: VecDeque<TaggedPacket>,
    writes: VecDeque<TaggedPacket>,
    events: mpsc::Sender<PeerEvent>,
    repairs: Repairs,
    delivery: Arc<Delivery>,
}

impl Feedback {
    fn new(events: mpsc::Sender<PeerEvent>, delivery: Arc<Delivery>) -> Self {
        Self {
            reads: VecDeque::new(),
            writes: VecDeque::new(),
            events,
            delivery,
            repairs: Repairs {
                credit: Repairs::BURST,
                warned: None,
            },
        }
    }
}

/// Save room for a short burst of ordinary losses. A prolonged outage is cheaper
/// to repair with a fresh picture than with repeated copies of the missed frames.
struct Repairs {
    credit: usize,
    warned: Option<(Instant, u32)>,
}

impl Repairs {
    const BURST: usize = 8 * crate::video::FRAGMENT;

    fn allow(
        &mut self,
        now: Instant,
        stamp: u32,
        bytes: usize,
        repeat: bool,
        events: &mpsc::Sender<PeerEvent>,
    ) -> bool {
        if !repeat {
            self.credit = (self.credit + bytes / 10).min(Self::BURST);
            return true;
        }
        if let Some(credit) = self.credit.checked_sub(bytes) {
            self.credit = credit;
            return true;
        }
        // Repeated requests for the same damaged picture say nothing new
        // about the next one. Its replacement already has a retry clock.
        if self.warned.is_none_or(|(at, picture)| {
            stamp != picture && now.saturating_duration_since(at) >= Duration::from_millis(250)
        }) && events.try_send(PeerEvent::RepairOverload).is_ok()
        {
            self.warned = Some((now, stamp));
        }
        false
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for Feedback {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = RtcError;
    type Time = Instant;

    fn handle_read(&mut self, mut message: TaggedPacket) -> std::result::Result<(), RtcError> {
        if matches!(message.message.packet, Packet::Rtcp(_)) {
            message.message.add(Attribute::DeliverToApplication);
        }
        self.reads.push_back(message);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.reads.pop_front()
    }

    fn handle_write(&mut self, message: TaggedPacket) -> std::result::Result<(), RtcError> {
        if let Packet::Rtp(packet) = &message.message.packet {
            let repeat = message.message.has(&Attribute::Retransmission);
            if (repeat && self.delivery.superseded(packet.header.timestamp))
                || !self.repairs.allow(
                    message.now,
                    packet.header.timestamp,
                    packet.payload.len(),
                    repeat,
                    &self.events,
                )
            {
                return Ok(());
            }
        }
        self.writes.push_back(message);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.writes.pop_front()
    }
}

impl Interceptor for Feedback {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_bursts_are_limited_without_dropping_new_video_or_flooding_the_session() {
        let (tx, mut rx) = mpsc::channel(1);
        let now = Instant::now();
        let mut budget = Repairs {
            credit: Repairs::BURST,
            warned: None,
        };
        let packet = crate::video::FRAGMENT;
        for _ in 0..8 {
            assert!(budget.allow(now, 17, packet, true, &tx));
        }
        assert!(rx.try_recv().is_err());
        assert!(!budget.allow(now, 17, packet, true, &tx));
        assert!(matches!(rx.try_recv(), Ok(PeerEvent::RepairOverload)));
        for _ in 0..10 {
            assert!(!budget.allow(now, 17, packet, true, &tx));
            assert!(budget.allow(now, 17, packet, false, &tx));
        }
        assert!(budget.allow(now, 17, packet, true, &tx));
        assert!(rx.try_recv().is_err());
        let later = now + Duration::from_secs(1);
        assert!(!budget.allow(later, 17, packet, true, &tx));
        assert!(rx.try_recv().is_err());
        assert!(!budget.allow(later, 18, packet, true, &tx));
        assert!(matches!(rx.try_recv(), Ok(PeerEvent::RepairOverload)));
    }

    #[test]
    fn an_answer_says_which_codecs_it_keeps_and_which_is_best() {
        let lines =
            |video| format!("v=0\r\nm=application 9 X 99\r\nm=video {video}\r\na=mid:0\r\n");
        assert_eq!(
            kept(&lines("9 UDP/TLS/RTP/SAVPF 99 96 120")),
            [(Codec::Av1, 99), (Codec::H264, 96)]
        );
        assert_eq!(kept(&lines("0 UDP/TLS/RTP/SAVPF 96")), []);
        assert_eq!(kept("v=0\r\n"), []);
    }

    #[test]
    fn section_names_survive_the_way_out_and_in() {
        let inner = "v=0\r\na=group:BUNDLE 0 1\r\nm=video\r\na=mid:0\r\na=mid:1\r\n";
        let outer = rename_sections(inner, name_of);
        assert!(outer.contains("BUNDLE video data\r\n") && outer.contains("a=mid:data\r\n"));
        assert_eq!(rename_sections(&outer, number_of), inner);
        assert_eq!(number_of("other"), "other");
    }

    #[test]
    fn the_round_trip_is_what_the_viewer_did_not_keep() {
        let clock = Clock::start();
        let ago = |units: u32, delay: u32| {
            clock.round_trip(&ReceptionReport {
                last_sender_report: clock.now().wrapping_sub(units),
                delay,
                ..Default::default()
            })
        };
        // Sent half a second ago and kept for three eighths.
        let trip = ago(32768, 24576).unwrap().as_millis();
        assert!((125..200).contains(&trip), "{trip}");
        assert_eq!(ago(100, 10_000), None);
        assert_eq!(clock.round_trip(&ReceptionReport::default()), None);
    }

    #[test]
    fn secure_turn_servers_are_found() {
        assert_eq!(secure_turn("t.example"), Some(("t.example", 5349)));
        assert_eq!(
            secure_turn("t.example:443?transport=tcp"),
            Some(("t.example", 443))
        );
        assert_eq!(secure_turn("[2001:db8::1]"), Some(("[2001:db8::1]", 5349)));
        assert_eq!(
            secure_turn("[2001:db8::1]:443"),
            Some(("[2001:db8::1]", 443))
        );
        assert_eq!(secure_turn("t.example?transport=udp"), None);
        assert_eq!(secure_turn(""), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_offer_is_the_one_described() {
        let plain = Extras {
            format_line: true,
            ..Extras::default()
        };
        let (events, _inbox) = mpsc::channel(64);
        let tls = tls::client(None).unwrap();
        let peer = Peer::new(
            &[],
            &[Codec::H264],
            Purpose::RemoteDesktop(plain),
            &tls,
            events,
        )
        .await
        .unwrap();
        let sdp = peer.offer().await.unwrap();
        let count = |text: &str| sdp.lines().filter(|line| line.starts_with(text)).count();
        assert_eq!(count("m="), 2, "{sdp}");
        assert_eq!(count("m=video "), 1);
        assert_eq!(count("m=application "), 1);
        for line in [
            "a=group:BUNDLE video data",
            "a=mid:video",
            "a=mid:data",
            "a=sendonly",
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
            "a=rtcp-fb:96 nack",
            "a=rtcp-fb:96 nack pli",
            "a=rtcp-fb:96 goog-remb",
        ] {
            assert!(sdp.lines().any(|l| l.trim_end() == line), "{line}\n{sdp}");
        }
        assert_eq!(count("a=rtpmap:"), 1, "{sdp}");
        assert_eq!(count("a=extmap:"), 0, "{sdp}");
        assert!(
            sdp.contains(&format!("a=ssrc:{} cname:{STREAM}", peer.ssrc)),
            "{sdp}"
        );
        assert!(sdp.contains(&format!("msid:{STREAM} ")), "{sdp}");
        peer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn extras_are_offered_only_when_asked_for() {
        let (events, _inbox) = mpsc::channel(64);
        let tls = tls::client(None).unwrap();
        let extras = Extras {
            format_line: false,
            playout_delay: true,
            arrival_estimate: true,
        };
        let codecs = [Codec::H265, Codec::H264];
        let purpose = Purpose::RemoteDesktop(extras);
        let peer = Peer::new(&[], &codecs, purpose, &tls, events).await;
        let peer = peer.unwrap();
        let sdp = peer.offer().await.unwrap();
        assert!(
            sdp.contains("m=video 9 UDP/TLS/RTP/SAVPF 98 96\r\n"),
            "{sdp}"
        );
        for text in [PLAYOUT_DELAY, TRANSPORT_CC, "a=rtcp-fb:96 transport-cc"] {
            assert!(sdp.contains(text), "{text}\n{sdp}");
        }
        assert!(!sdp.contains("a=fmtp:96"), "{sdp}");
        peer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn screen_sharing_has_its_own_channels_and_description() {
        let (events, _inbox) = mpsc::channel(64);
        let tls = tls::client(None).unwrap();
        let purpose = Purpose::ScreenSharing;
        let peer = Peer::new(&[], &[Codec::H264], purpose, &tls, events).await;
        let peer = peer.unwrap();
        let sdp = peer.offer().await.unwrap();
        for line in [
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e02a",
            "a=rtcp-fb:96 nack pli",
            "a=rtcp-fb:96 ccm fir",
            "a=sendonly",
        ] {
            assert!(sdp.lines().any(|l| l.trim_end() == line), "{line}\n{sdp}");
        }
        assert_eq!(peer.channels.len(), 2);
        assert_eq!(peer.viewer_address().await, None);
        peer.close().await.unwrap();
    }
}
