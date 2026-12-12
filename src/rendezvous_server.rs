#[cfg(test)]
mod compatibility_tests;
mod management;
mod registration;
mod registry;

use crate::common::*;
use crate::peer::*;
use crate::protocol::rendezvous::{
    register_pk_response::Result::{INVALID_ID_FORMAT, TOO_FREQUENT, UUID_MISMATCH},
    *,
};
use crate::{
    handshake::Handshake,
    signaling::{Routes, MAX_SIGNAL_BYTES},
};
use hbb_common::{
    allow_err, bail,
    bytes::{Bytes, BytesMut},
    bytes_codec::BytesCodec,
    config,
    futures::future::join_all,
    futures_util::{
        sink::SinkExt,
        stream::{SplitSink, StreamExt},
    },
    log,
    protobuf::{Message as _, MessageField},
    sodiumoxide::crypto::sign,
    tcp::Encrypt,
    tcp::{listen_any, FramedStream},
    timeout,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::{mpsc, Mutex, Semaphore},
        time::{interval, Duration},
    },
    tokio_util::codec::Framed,
    try_into_v4,
    udp::FramedSocket,
    AddrMangle, ResultType,
};
use ipnetwork::Ipv4Network;

use crate::jwt;
use once_cell::sync::Lazy;
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    sync::Arc,
    time::Instant,
};

#[derive(Clone, Debug)]
enum Data {
    Msg(Box<RendezvousMessage>, SocketAddr),
    RelayServers0(String),
    RelayServers(RelayServers),
}

const MANAGEMENT_REQUEST_LIMIT: usize = 1024;
const MANAGEMENT_RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
type TcpStreamSink = SplitSink<Framed<TcpStream, BytesCodec>, Bytes>;
type WsSink = SplitSink<tokio_tungstenite::WebSocketStream<TcpStream>, tungstenite::Message>;
struct SafeWsSink {
    sink: WsSink,
    encrypt: Option<Encrypt>,
}

struct SafeTcpStreamSink {
    sink: TcpStreamSink,
    encrypt: Option<Encrypt>,
}
enum Sink {
    Wss(SafeWsSink),
    Tss(SafeTcpStreamSink),
}

impl Sink {
    async fn send(&mut self, msg: &RendezvousMessage) {
        if let Ok(mut bytes) = msg.write_to_bytes() {
            match self {
                Sink::Wss(s) => {
                    if let Some(key) = s.encrypt.as_mut() {
                        bytes = key.enc(&bytes);
                    }
                    allow_err!(s.sink.send(tungstenite::Message::Binary(bytes)).await)
                }
                Sink::Tss(s) => {
                    if let Some(key) = s.encrypt.as_mut() {
                        bytes = key.enc(&bytes);
                    }
                    allow_err!(s.sink.send(Bytes::from(bytes)).await)
                }
            }
        }
    }
}
type Sender = mpsc::UnboundedSender<Data>;
type Receiver = mpsc::UnboundedReceiver<Data>;
static ROTATION_RELAY_SERVER: AtomicUsize = AtomicUsize::new(0);
type RelayServers = Vec<String>;
const CHECK_RELAY_TIMEOUT: u64 = 3_000;
static ALWAYS_USE_RELAY: AtomicBool = AtomicBool::new(false);
static MUST_LOGIN: AtomicBool = AtomicBool::new(false);
const PUNCH_REQ_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_PUNCH_REQS: usize = 10_000;
static API_UDP_SLOTS: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(128)));
static SIGNALING_SLOTS: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(4096)));

#[derive(Clone)]
struct PunchReqEntry {
    tm: Instant,
    from_ip: String,
    to_ip: String,
    to_id: String,
}

static PUNCH_REQS: Lazy<Mutex<VecDeque<PunchReqEntry>>> = Lazy::new(|| Mutex::new(VecDeque::new()));

#[derive(Clone)]
struct Inner {
    serial: i32,
    version: String,
    software_url: String,
    mask: Option<Ipv4Network>,
    local_ip: String,
    sk: Option<sign::SecretKey>,
}

#[derive(Clone)]
pub struct RendezvousServer {
    tcp_punch: Arc<Mutex<HashMap<SocketAddr, Arc<Mutex<Sink>>>>>,
    ice_routes: Arc<Mutex<Routes>>,
    pm: PeerMap,
    tx: Sender,
    relay_servers: Arc<RelayServers>,
    relay_servers0: Arc<RelayServers>,
    rendezvous_servers: Arc<Vec<String>>,
    inner: Arc<Inner>,
    ws_map: Arc<Mutex<HashMap<SocketAddr, Arc<Mutex<Sink>>>>>,
}

enum LoopFailure {
    UdpSocket,
    Listener3,
    Listener2,
    Listener,
}

impl RendezvousServer {
    #[tokio::main(flavor = "multi_thread")]
    pub async fn start(port: i32, serial: i32, key: &str, rmem: usize) -> ResultType<()> {
        crate::api_bridge::validate_config()?;
        let (key, sk) = Self::get_server_sk(key);
        let nat_port = port - 1;
        let ws_port = port + 2;
        let pm = PeerMap::new().await?;
        log::info!("serial={}", serial);
        let rendezvous_servers = get_servers(&get_arg("rendezvous-servers"), "rendezvous-servers");
        log::info!("Listening on tcp/udp :{}", port);
        log::info!("Listening on tcp :{}, extra port for NAT test", nat_port);
        log::info!("Listening on websocket :{}", ws_port);
        let mut socket = create_udp_listener(port, rmem).await?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Data>();
        let software_url = get_arg("software-url");
        let version = hbb_common::get_version_from_url(&software_url);
        if !version.is_empty() {
            log::info!("software_url: {}, version: {}", software_url, version);
        }
        let mask = get_arg("mask").parse().ok();
        let local_ip = if mask.is_none() {
            "".to_owned()
        } else {
            get_arg_or(
                "local-ip",
                local_ip_address::local_ip()
                    .map(|x| x.to_string())
                    .unwrap_or_default(),
            )
        };
        let mut rs = Self {
            tcp_punch: Arc::new(Mutex::new(HashMap::new())),
            ice_routes: Default::default(),
            pm,
            tx: tx.clone(),
            relay_servers: Default::default(),
            relay_servers0: Default::default(),
            rendezvous_servers: Arc::new(rendezvous_servers),
            inner: Arc::new(Inner {
                serial,
                version,
                software_url,
                sk,
                mask,
                local_ip,
            }),
            ws_map: Arc::new(Mutex::new(HashMap::new())),
        };
        log::info!("mask: {:?}", rs.inner.mask);
        log::info!("local-ip: {:?}", rs.inner.local_ip);
        std::env::set_var("PORT_FOR_API", port.to_string());
        rs.parse_relay_servers(&get_arg("relay-servers"));
        let mut listener = create_tcp_listener(port).await?;
        let mut listener2 = create_tcp_listener(nat_port).await?;
        let mut listener3 = create_tcp_listener(ws_port).await?;
        let test_addr = std::env::var("TEST_HBBS").unwrap_or_default();
        if std::env::var("ALWAYS_USE_RELAY")
            .unwrap_or_default()
            .to_uppercase()
            == "Y"
        {
            ALWAYS_USE_RELAY.store(true, Ordering::SeqCst);
        }
        log::info!(
            "ALWAYS_USE_RELAY={}",
            if ALWAYS_USE_RELAY.load(Ordering::SeqCst) {
                "Y"
            } else {
                "N"
            }
        );

        let must_login = get_arg("must-login");
        log::debug!("must_login={}", must_login);
        if must_login.to_uppercase() == "Y"
            || (must_login.is_empty()
                && std::env::var("MUST_LOGIN")
                    .unwrap_or_default()
                    .to_uppercase()
                    == "Y")
        {
            MUST_LOGIN.store(true, Ordering::SeqCst);
        }

        log::info!(
            "MUST_LOGIN={}",
            if MUST_LOGIN.load(Ordering::SeqCst) {
                "Y"
            } else {
                "N"
            }
        );
        if test_addr.to_lowercase() != "no" {
            let test_addr = if test_addr.is_empty() {
                listener.local_addr()?
            } else {
                test_addr.parse()?
            };
            tokio::spawn(async move {
                if let Err(err) = test_hbbs(test_addr).await {
                    if test_addr.is_ipv6() && test_addr.ip().is_unspecified() {
                        let mut test_addr = test_addr;
                        test_addr.set_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                        if let Err(err) = test_hbbs(test_addr).await {
                            log::error!("Failed to run hbbs test with {test_addr}: {err}");
                            std::process::exit(1);
                        }
                    } else {
                        log::error!("Failed to run hbbs test with {test_addr}: {err}");
                        std::process::exit(1);
                    }
                }
            });
        };
        let main_task = async move {
            loop {
                log::info!("Start");
                match rs
                    .io_loop(
                        &mut rx,
                        &mut listener,
                        &mut listener2,
                        &mut listener3,
                        &mut socket,
                        &key,
                    )
                    .await
                {
                    LoopFailure::UdpSocket => {
                        drop(socket);
                        socket = create_udp_listener(port, rmem).await?;
                    }
                    LoopFailure::Listener => {
                        drop(listener);
                        listener = create_tcp_listener(port).await?;
                    }
                    LoopFailure::Listener2 => {
                        drop(listener2);
                        listener2 = create_tcp_listener(nat_port).await?;
                    }
                    LoopFailure::Listener3 => {
                        drop(listener3);
                        listener3 = create_tcp_listener(ws_port).await?;
                    }
                }
            }
        };
        let listen_signal = listen_signal();
        tokio::select!(
            res = main_task => res,
            res = listen_signal => res,
        )
    }

    async fn io_loop(
        &mut self,
        rx: &mut Receiver,
        listener: &mut TcpListener,
        listener2: &mut TcpListener,
        listener3: &mut TcpListener,
        socket: &mut FramedSocket,
        key: &str,
    ) -> LoopFailure {
        let mut timer_check_relay = interval(Duration::from_millis(CHECK_RELAY_TIMEOUT));
        loop {
            tokio::select! {
                _ = timer_check_relay.tick() => {
                    if self.relay_servers0.len() > 1 {
                        let rs = self.relay_servers0.clone();
                        let tx = self.tx.clone();
                        tokio::spawn(async move {
                            check_relay_servers(rs, tx).await;
                        });
                    }
                }
                Some(data) = rx.recv() => {
                    match data {
                        Data::Msg(msg, addr) => { allow_err!(socket.send(msg.as_ref(), addr).await); }
                        Data::RelayServers0(rs) => { self.parse_relay_servers(&rs); }
                        Data::RelayServers(rs) => { self.relay_servers = Arc::new(rs); }
                    }
                }
                res = socket.next() => {
                    match res {
                        Some(Ok((bytes, addr))) => {
                            if let Err(err) = self.handle_udp(&bytes, addr.into(), socket, key).await {
                                if err.is::<std::io::Error>() {
                                    log::error!("UDP socket failure: {err}");
                                    return LoopFailure::UdpSocket;
                                }
                                log::warn!("UDP request failed: {err}");
                            }
                        }
                        Some(Err(err)) => {
                            log::error!("udp failure: {}", err);
                            return LoopFailure::UdpSocket;
                        }
                        None => return LoopFailure::UdpSocket,
                    }
                }
                res = listener2.accept() => {
                    match res {
                        Ok((stream, addr))  => {
                            stream.set_nodelay(true).ok();
                            self.handle_listener2(stream, addr).await;
                        }
                        Err(err) => {
                           log::error!("listener2.accept failed: {}", err);
                           return LoopFailure::Listener2;
                        }
                    }
                }
                res = listener3.accept() => {
                    match res {
                        Ok((stream, addr))  => {
                            stream.set_nodelay(true).ok();
                            self.handle_listener(stream, addr, key, true).await;
                        }
                        Err(err) => {
                           log::error!("listener3.accept failed: {}", err);
                           return LoopFailure::Listener3;
                        }
                    }
                }
                res = listener.accept() => {
                    match res {
                        Ok((stream, addr)) => {
                            stream.set_nodelay(true).ok();
                            self.handle_listener(stream, addr, key, false).await;
                        }
                       Err(err) => {
                           log::error!("listener.accept failed: {}", err);
                           return LoopFailure::Listener;
                       }
                    }
                }
            }
        }
    }

    #[inline]
    async fn handle_udp(
        &mut self,
        bytes: &BytesMut,
        addr: SocketAddr,
        socket: &mut FramedSocket,
        key: &str,
    ) -> ResultType<()> {
        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(bytes) {
            if crate::api_bridge::configured()
                && matches!(
                    msg_in.union,
                    Some(rendezvous_message::Union::RegisterPeer(_))
                        | Some(rendezvous_message::Union::RegisterPk(_))
                        | Some(rendezvous_message::Union::PunchHoleRequest(_))
                )
            {
                // HTTP admission must not stall UDP traffic or the management listener.
                if let Ok(permit) = API_UDP_SLOTS.clone().try_acquire_owned() {
                    let mut server = self.clone();
                    let key = key.to_owned();
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Err(err) = server.handle_api_udp(msg_in, addr, &key).await {
                            log::trace!("API UDP request failed: {err}");
                        }
                    });
                }
                return Ok(());
            }
            match msg_in.union {
                Some(rendezvous_message::Union::RegisterPeer(rp)) => {
                    for reply in self.registration_replies(rp, addr).await {
                        socket.send(&reply, addr).await?;
                    }
                }
                Some(rendezvous_message::Union::RegisterPk(rk)) => {
                    let reply = self.register_pk_reply(rk, addr, false).await;
                    socket.send(&reply, addr).await?;
                }
                Some(rendezvous_message::Union::PunchHoleRequest(ph)) => {
                    if !ph.webrtc_sdp_offer.is_empty() {
                        return Ok(());
                    }
                    if self.pm.is_in_memory(&ph.id).await {
                        self.handle_udp_punch_hole_request(addr, ph, key).await?;
                    } else {
                        // Fetch a peer not yet loaded into memory without blocking the UDP loop.
                        let mut me = self.clone();
                        let key = key.to_owned();
                        tokio::spawn(async move {
                            allow_err!(me.handle_udp_punch_hole_request(addr, ph, &key).await);
                        });
                    }
                }
                Some(rendezvous_message::Union::PunchHoleSent(phs)) => {
                    self.handle_hole_sent(phs, addr, Some(socket)).await?;
                }
                Some(rendezvous_message::Union::LocalAddr(la)) => {
                    self.handle_local_addr(la, addr, Some(socket)).await?;
                }
                Some(rendezvous_message::Union::TestNatRequest(tar)) => {
                    let mut msg_out = RendezvousMessage::new();
                    let res = TestNatResponse {
                        port: addr.port() as _,
                        cu: MessageField::from_option(self.config_update(tar.serial)),
                        ..Default::default()
                    };
                    msg_out.set_test_nat_response(res);
                    socket.send(&msg_out, addr).await?;
                }
                Some(rendezvous_message::Union::ConfigureUpdate(mut cu)) => {
                    if try_into_v4(addr).ip().is_loopback() && cu.serial > self.inner.serial {
                        let mut inner: Inner = (*self.inner).clone();
                        inner.serial = cu.serial;
                        self.inner = Arc::new(inner);
                        self.rendezvous_servers = Arc::new(
                            cu.rendezvous_servers
                                .drain(..)
                                .filter(|x| {
                                    !x.is_empty()
                                        && test_if_valid_server(x, "rendezvous-server").is_ok()
                                })
                                .collect(),
                        );
                        log::info!(
                            "configure updated: serial={} rendezvous-servers={:?}",
                            self.inner.serial,
                            self.rendezvous_servers
                        );
                    }
                }
                Some(rendezvous_message::Union::SoftwareUpdate(su))
                    if !self.inner.version.is_empty() && su.url != self.inner.version =>
                {
                    let mut msg_out = RendezvousMessage::new();
                    msg_out.set_software_update(SoftwareUpdate {
                        url: self.inner.software_url.clone(),
                        ..Default::default()
                    });
                    socket.send(&msg_out, addr).await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn handle_api_udp(
        &mut self,
        message: RendezvousMessage,
        addr: SocketAddr,
        key: &str,
    ) -> ResultType<()> {
        match message.union {
            Some(rendezvous_message::Union::RegisterPeer(rp)) => {
                for reply in self.registration_replies(rp, addr).await {
                    self.tx.send(Data::Msg(reply.into(), addr))?;
                }
            }
            Some(rendezvous_message::Union::RegisterPk(rk)) => {
                let reply = self.register_pk_reply(rk, addr, false).await;
                self.tx.send(Data::Msg(reply.into(), addr))?;
            }
            Some(rendezvous_message::Union::PunchHoleRequest(ph))
                if ph.webrtc_sdp_offer.is_empty() =>
            {
                self.handle_udp_punch_hole_request(addr, ph, key).await?;
            }
            _ => {}
        }
        Ok(())
    }

    #[inline]
    async fn handle_tcp(
        &mut self,
        msg_in: RendezvousMessage,
        sink: &mut Option<Sink>,
        addr: SocketAddr,
        key: &str,
        ws: bool,
    ) -> bool {
        match msg_in.union {
            Some(rendezvous_message::Union::RegisterPeer(rp)) => {
                for reply in self.registration_replies(rp, addr).await {
                    self.respond_to_connection(sink, reply, addr).await;
                }
                return ws;
            }
            Some(rendezvous_message::Union::PunchHoleRequest(ph)) => {
                // there maybe several attempt, so sink can be none
                if let Some(sink) = sink.take() {
                    self.tcp_punch
                        .lock()
                        .await
                        .insert(try_into_v4(addr), Arc::new(Mutex::new(sink)));
                }
                if let Err(err) = self.handle_tcp_punch_hole_request(addr, ph, key, ws).await {
                    log::debug!("Rejected punch request: {err}");
                    return false;
                }
                return true;
            }
            Some(rendezvous_message::Union::RequestRelay(mut rf)) => {
                // Legacy clients omit the key on HBBS relay requests; HBBR verifies it when pairing.
                if !key.is_empty() && !rf.licence_key.is_empty() && rf.licence_key != key {
                    let mut response = RendezvousMessage::new();
                    response.set_relay_response(RelayResponse {
                        refuse_reason: "Invalid server key".into(),
                        ..Default::default()
                    });
                    self.respond_to_connection(sink, response, addr).await;
                    return false;
                }
                let policy = match self
                    .authorize_connection(&rf.id, &rf.token, &rf.switch_code)
                    .await
                {
                    Ok(policy) => policy,
                    Err(err) => {
                        log::warn!("Relay authorization failed: {err}");
                        let mut response = RendezvousMessage::new();
                        response.set_relay_response(RelayResponse { refuse_reason: "Connection authorization failed; please login or check server policy".into(), ..Default::default() });
                        self.respond_to_connection(sink, response, addr).await;
                        return false;
                    }
                };
                rf.control_permissions = policy.permissions().into();
                rf.controlled_context = policy.context().into();
                // there maybe several attempt, so sink can be none
                if let Some(sink) = sink.take() {
                    self.tcp_punch
                        .lock()
                        .await
                        .insert(try_into_v4(addr), Arc::new(Mutex::new(sink)));
                }
                if let Some(peer) = self.pm.get_in_memory(&rf.id).await {
                    let mut msg_out = RendezvousMessage::new();
                    rf.socket_addr = AddrMangle::encode(addr).into();
                    msg_out.set_request_relay(rf);
                    let peer_addr = peer.read().await.socket_addr;
                    allow_err!(self.send_to_peer(msg_out, peer_addr).await);
                }
                return true;
            }
            Some(rendezvous_message::Union::RelayResponse(mut rr)) => {
                let addr_b = try_into_v4(AddrMangle::decode(&rr.socket_addr));
                if !rr.webrtc_sdp_answer.is_empty()
                    && !self
                        .ice_routes
                        .lock()
                        .await
                        .answer_allowed(&addr_b, try_into_v4(addr))
                {
                    return false;
                }
                rr.socket_addr = Default::default();
                let id = rr.id();
                if !id.is_empty() {
                    let pk = match self.get_pk(&rr.version, id.to_owned()).await {
                        Ok(pk) => pk,
                        Err(err) => {
                            log::error!("Failed to load relay peer: {err}");
                            return false;
                        }
                    };
                    rr.set_pk(pk);
                }
                let mut msg_out = RendezvousMessage::new();
                if !rr.relay_server.is_empty() {
                    if self.is_lan(addr_b) {
                        // https://github.com/rustdesk/rustdesk-server/issues/24
                        rr.relay_server = self.inner.local_ip.clone();
                    } else if rr.relay_server == self.inner.local_ip {
                        rr.relay_server = self.get_relay_server(addr.ip(), addr_b.ip());
                    }
                }
                rr.feedback = i32::from(crate::api_bridge::configured() || !jwt::SECRET.is_empty());
                msg_out.set_relay_response(rr);
                allow_err!(self.send_to_tcp_sync(msg_out, addr_b).await);
            }
            Some(rendezvous_message::Union::PunchHoleSent(phs)) => {
                allow_err!(self.handle_hole_sent(phs, addr, None).await);
            }
            Some(rendezvous_message::Union::LocalAddr(la)) => {
                allow_err!(self.handle_local_addr(la, addr, None).await);
            }
            Some(rendezvous_message::Union::TestNatRequest(tar)) => {
                let mut msg_out = RendezvousMessage::new();
                let res = TestNatResponse {
                    port: addr.port() as _,
                    cu: MessageField::from_option(self.config_update(tar.serial)),
                    ..Default::default()
                };
                msg_out.set_test_nat_response(res);
                self.respond_to_connection(sink, msg_out, addr).await;
            }
            Some(rendezvous_message::Union::RegisterPk(rk)) => {
                let reply = self.register_pk_reply(rk, addr, ws).await;
                let ok = reply.register_pk_response().result.enum_value_or_default()
                    == register_pk_response::Result::OK;
                self.respond_to_connection(sink, reply, addr).await;
                if ok && ws {
                    if let Some(sink) = sink.take() {
                        self.ws_map
                            .lock()
                            .await
                            .insert(try_into_v4(addr), Arc::new(Mutex::new(sink)));
                    }
                }
                return ok;
            }
            Some(rendezvous_message::Union::IceCandidate(ice)) => {
                return match self.handle_ice(ice, addr).await {
                    Ok(()) => true,
                    Err(err) => {
                        log::debug!("Rejected ICE candidate: {err}");
                        false
                    }
                };
            }
            Some(rendezvous_message::Union::HttpProxyRequest(request)) => {
                if ws {
                    return false;
                }
                let result = crate::api_bridge::proxy(request, addr.ip()).await;
                let mut response = RendezvousMessage::new();
                response.set_http_proxy_response(result.unwrap_or_else(|_| HttpProxyResponse {
                    status: 502,
                    error: "API proxy unavailable or request rejected".into(),
                    ..Default::default()
                }));
                self.respond_to_connection(sink, response, addr).await;
            }
            Some(rendezvous_message::Union::OnlineRequest(or)) => {
                let states = self.peers_online_state(or.peers).await;
                let mut msg_out = RendezvousMessage::new();
                msg_out.set_online_response(OnlineResponse {
                    states: states.into(),
                    ..Default::default()
                });
                self.respond_to_connection(sink, msg_out, addr).await;
            }
            _ => {}
        }
        false
    }

    async fn authorize_connection(
        &self,
        id: &str,
        token: &str,
        switch_code: &str,
    ) -> ResultType<crate::api_bridge::Policy> {
        let must_login = MUST_LOGIN.load(Ordering::SeqCst);
        if crate::api_bridge::configured() {
            let (uuid, pk) = if let Some(peer) = self.pm.get(id).await? {
                let peer = peer.read().await;
                (peer.uuid.clone(), peer.pk.clone())
            } else {
                (Bytes::new(), Bytes::new())
            };
            return crate::api_bridge::authorize(id, token, switch_code, must_login, &uuid, &pk)
                .await;
        }
        if must_login {
            jwt::verify_token(token).map_err(|e| hbb_common::anyhow::anyhow!(e))?;
        }
        Ok(Default::default())
    }

    async fn peers_online_state(&mut self, peers: Vec<String>) -> BytesMut {
        let mut states = BytesMut::zeroed(peers.len().div_ceil(8));
        for (i, peer_id) in peers.iter().enumerate() {
            if let Some(peer) = self.pm.get_in_memory(peer_id).await {
                let elapsed = peer.read().await.last_reg_time.elapsed();
                // bytes index from left to right
                let states_idx = i / 8;
                let bit_idx = 7 - i % 8;
                if elapsed < REG_TIMEOUT {
                    states[states_idx] |= 0x01 << bit_idx;
                }
            }
        }
        states
    }

    #[inline]
    async fn handle_hole_sent(
        &mut self,
        phs: PunchHoleSent,
        addr: SocketAddr,
        socket: Option<&mut FramedSocket>,
    ) -> ResultType<()> {
        // punch hole sent from B, tell A that B is ready to be connected
        let addr_a = try_into_v4(AddrMangle::decode(&phs.socket_addr));
        if !phs.webrtc_sdp_answer.is_empty()
            && !self
                .ice_routes
                .lock()
                .await
                .answer_allowed(&addr_a, try_into_v4(addr))
        {
            return Ok(());
        }
        log::debug!(
            "{} punch hole response to {:?} from {:?}",
            if socket.is_none() { "TCP" } else { "UDP" },
            addr_a,
            addr
        );
        let mut msg_out = RendezvousMessage::new();
        let tcp_response = self.tcp_punch.lock().await.contains_key(&addr_a);
        let mut p = PunchHoleResponse {
            feedback: i32::from(crate::api_bridge::configured() || !jwt::SECRET.is_empty()),
            socket_addr: AddrMangle::encode(addr).into(),
            pk: self.get_pk(&phs.version, phs.id).await?,
            relay_server: phs.relay_server.clone(),
            is_udp: socket.is_some() && tcp_response,
            webrtc_sdp_answer: phs.webrtc_sdp_answer,
            upnp_port: phs.upnp_port,
            socket_addr_v6: phs.socket_addr_v6,
            ..Default::default()
        };
        if let Ok(t) = phs.nat_type.enum_value() {
            p.set_nat_type(t);
        }
        msg_out.set_punch_hole_response(p);
        if tcp_response {
            self.send_to_tcp(msg_out, addr_a).await;
        } else if let Some(socket) = socket {
            socket.send(&msg_out, addr_a).await?;
        }

        Ok(())
    }

    #[inline]
    async fn handle_local_addr(
        &mut self,
        la: LocalAddr,
        addr: SocketAddr,
        socket: Option<&mut FramedSocket>,
    ) -> ResultType<()> {
        // relay local addrs of B to A
        let addr_a = AddrMangle::decode(&la.socket_addr);
        log::debug!(
            "{} local addrs response to {:?} from {:?}",
            if socket.is_none() { "TCP" } else { "UDP" },
            addr_a,
            addr
        );
        let mut msg_out = RendezvousMessage::new();
        let mut p = PunchHoleResponse {
            feedback: i32::from(crate::api_bridge::configured() || !jwt::SECRET.is_empty()),
            socket_addr: la.local_addr.clone(),
            pk: self.get_pk(&la.version, la.id).await?,
            relay_server: la.relay_server,
            socket_addr_v6: la.socket_addr_v6,
            ..Default::default()
        };
        p.set_is_local(true);
        msg_out.set_punch_hole_response(p);
        if let Some(socket) = socket {
            socket.send(&msg_out, addr_a).await?;
        } else {
            self.send_to_tcp(msg_out, addr_a).await;
        }
        Ok(())
    }

    #[inline]
    async fn handle_punch_hole_request(
        &mut self,
        addr: SocketAddr,
        ph: PunchHoleRequest,
        key: &str,
        ws: bool,
    ) -> ResultType<(RendezvousMessage, Option<SocketAddr>)> {
        let mut ph = ph;
        if !key.is_empty() && ph.licence_key != key {
            log::warn!(
                "Authentication failed from {} for peer {} - invalid key",
                addr,
                ph.id
            );
            let mut msg_out = RendezvousMessage::new();
            msg_out.set_punch_hole_response(PunchHoleResponse {
                failure: punch_hole_response::Failure::LICENSE_MISMATCH.into(),
                ..Default::default()
            });
            return Ok((msg_out, None));
        }
        let policy = match self
            .authorize_connection(&ph.id, &ph.token, &ph.switch_code)
            .await
        {
            Ok(policy) => policy,
            Err(err) => {
                log::warn!("Connection authorization failed: {err}");
                let mut response = RendezvousMessage::new();
                response.set_punch_hole_response(PunchHoleResponse {
                    other_failure:
                        "Connection authorization failed; please login or check server policy"
                            .into(),
                    ..Default::default()
                });
                return Ok((response, None));
            }
        };
        // Enforced hbbr policy must not be bypassed by an SDP declaring full ICE.
        if ALWAYS_USE_RELAY.load(Ordering::SeqCst) {
            ph.webrtc_sdp_offer.clear();
        }
        let session = if ph.webrtc_sdp_offer.is_empty() {
            None
        } else {
            Some(crate::signaling::offer_session(&ph.webrtc_sdp_offer)?)
        };
        let id = ph.id;
        // punch hole request from A, relay to B,
        // check if in same intranet first,
        // fetch local addrs if in same intranet.
        // because punch hole won't work if in the same intranet,
        // all routers will drop such self-connections.
        if let Some(peer) = self.pm.get(&id).await? {
            let (elapsed, peer_addr) = {
                let r = peer.read().await;
                (r.last_reg_time.elapsed(), r.socket_addr)
            };
            if elapsed >= REG_TIMEOUT {
                let mut msg_out = RendezvousMessage::new();
                msg_out.set_punch_hole_response(PunchHoleResponse {
                    failure: punch_hole_response::Failure::OFFLINE.into(),
                    ..Default::default()
                });
                return Ok((msg_out, None));
            }
            {
                let from_ip = try_into_v4(addr).ip().to_string();
                let to_ip = try_into_v4(peer_addr).ip().to_string();
                let mut requests = PUNCH_REQS.lock().await;
                while requests
                    .front()
                    .is_some_and(|entry| entry.tm.elapsed().as_secs() >= PUNCH_REQ_TTL_SECS)
                {
                    requests.pop_front();
                }
                let duplicate = requests.iter().rev().take(30).any(|entry| {
                    entry.from_ip == from_ip
                        && entry.to_id == id
                        && entry.tm.elapsed().as_secs() < 60
                });
                if !duplicate {
                    if requests.len() >= MAX_PUNCH_REQS {
                        requests.pop_front();
                    }
                    requests.push_back(PunchReqEntry {
                        tm: Instant::now(),
                        from_ip,
                        to_ip,
                        to_id: id.clone(),
                    });
                }
            }
            let mut msg_out = RendezvousMessage::new();
            let peer_is_lan = self.is_lan(peer_addr);
            let is_lan = self.is_lan(addr);
            let mut relay_server = self.get_relay_server(addr.ip(), peer_addr.ip());
            if ALWAYS_USE_RELAY.load(Ordering::SeqCst) || (peer_is_lan ^ is_lan) {
                if peer_is_lan {
                    // https://github.com/rustdesk/rustdesk-server/issues/24
                    relay_server = self.inner.local_ip.clone()
                }
                ph.nat_type = NatType::SYMMETRIC.into(); // will force relay
            }
            let same_intranet: bool = !ws
                && (peer_is_lan && is_lan || {
                    match (peer_addr, addr) {
                        (SocketAddr::V4(a), SocketAddr::V4(b)) => a.ip() == b.ip(),
                        (SocketAddr::V6(a), SocketAddr::V6(b)) => a.ip() == b.ip(),
                        _ => false,
                    }
                });
            if let Some(session) = session {
                self.ice_routes.lock().await.insert(
                    try_into_v4(addr),
                    id.clone(),
                    try_into_v4(peer_addr),
                    session,
                )?;
            }
            let socket_addr = AddrMangle::encode(addr).into();
            if same_intranet && ph.webrtc_sdp_offer.is_empty() {
                log::debug!(
                    "Fetch local addr {:?} {:?} request from {:?}",
                    id,
                    peer_addr,
                    addr
                );
                msg_out.set_fetch_local_addr(FetchLocalAddr {
                    socket_addr,
                    relay_server,
                    socket_addr_v6: ph.socket_addr_v6,
                    control_permissions: policy.permissions().into(),
                    controlled_context: policy.context().into(),
                    ..Default::default()
                });
            } else {
                log::debug!(
                    "Punch hole {:?} {:?} request from {:?}",
                    id,
                    peer_addr,
                    addr
                );
                msg_out.set_punch_hole(PunchHole {
                    socket_addr,
                    nat_type: ph.nat_type,
                    relay_server,
                    udp_port: ph.udp_port,
                    force_relay: ph.force_relay || ALWAYS_USE_RELAY.load(Ordering::SeqCst),
                    upnp_port: ph.upnp_port,
                    socket_addr_v6: ph.socket_addr_v6,
                    control_permissions: policy.permissions().into(),
                    controlled_context: policy.context().into(),
                    webrtc_sdp_offer: ph.webrtc_sdp_offer,
                    ..Default::default()
                });
            }
            //
            Ok((msg_out, Some(peer_addr)))
        } else {
            let mut msg_out = RendezvousMessage::new();
            msg_out.set_punch_hole_response(PunchHoleResponse {
                failure: punch_hole_response::Failure::ID_NOT_EXIST.into(),
                ..Default::default()
            });
            Ok((msg_out, None))
        }
    }

    #[inline]
    async fn handle_online_request(
        &mut self,
        stream: &mut FramedStream,
        peers: Vec<String>,
    ) -> ResultType<()> {
        let states = self.peers_online_state(peers).await;

        let mut msg_out = RendezvousMessage::new();
        msg_out.set_online_response(OnlineResponse {
            states: states.into(),
            ..Default::default()
        });
        stream.send(&msg_out).await?;

        Ok(())
    }

    #[inline]
    async fn send_to_tcp(&mut self, msg: RendezvousMessage, addr: SocketAddr) {
        allow_err!(self.send_to_tcp_sync(msg, addr).await);
    }

    #[inline]
    async fn send_to_sink(sink: &mut Option<Sink>, msg: RendezvousMessage) {
        if let Some(sink) = sink.as_mut() {
            sink.send(&msg).await;
        }
    }

    #[inline]
    async fn send_to_tcp_sync(
        &mut self,
        msg: RendezvousMessage,
        addr: SocketAddr,
    ) -> ResultType<()> {
        let addr = try_into_v4(addr);
        let keep = self.ice_routes.lock().await.has(&addr);
        let sink = {
            let mut sinks = self.tcp_punch.lock().await;
            if keep {
                sinks.get(&addr).cloned()
            } else {
                sinks.remove(&addr)
            }
        };
        if let Some(sink) = sink {
            timeout(3000, async { sink.lock().await.send(&msg).await }).await?;
        }
        Ok(())
    }

    async fn send_to_peer(&self, msg: RendezvousMessage, addr: SocketAddr) -> ResultType<()> {
        let sink = self.ws_map.lock().await.get(&try_into_v4(addr)).cloned();
        if let Some(sink) = sink {
            timeout(3000, async { sink.lock().await.send(&msg).await }).await?;
        } else {
            self.tx.send(Data::Msg(msg.into(), addr))?;
        }
        Ok(())
    }

    async fn respond_to_connection(
        &self,
        sink: &mut Option<Sink>,
        msg: RendezvousMessage,
        addr: SocketAddr,
    ) {
        if sink.is_some() {
            Self::send_to_sink(sink, msg).await;
        } else {
            let stored = self.ws_map.lock().await.get(&try_into_v4(addr)).cloned();
            let stored = match stored {
                Some(stored) => Some(stored),
                None => self.tcp_punch.lock().await.get(&try_into_v4(addr)).cloned(),
            };
            if let Some(stored) = stored {
                allow_err!(timeout(3000, async { stored.lock().await.send(&msg).await }).await);
            }
        }
    }

    async fn handle_ice(&mut self, mut ice: IceCandidate, from: SocketAddr) -> ResultType<()> {
        let from = try_into_v4(from);
        let to_peer = !ice.id.is_empty();
        let controller = if to_peer {
            from
        } else {
            try_into_v4(AddrMangle::decode(&ice.socket_addr))
        };
        let target = self.ice_routes.lock().await.candidate(
            from,
            controller,
            &ice.id,
            &ice.session_key,
            &ice.candidate,
        );
        let Some(target) = target else {
            bail!("Invalid or expired ICE route");
        };
        ice.socket_addr = Default::default();
        ice.id.clear();
        let mut msg = RendezvousMessage::new();
        msg.set_ice_candidate(ice);
        if to_peer {
            self.send_to_peer(msg, target).await
        } else {
            self.send_to_tcp_sync(msg, target).await
        }
    }

    #[inline]
    async fn handle_tcp_punch_hole_request(
        &mut self,
        addr: SocketAddr,
        ph: PunchHoleRequest,
        key: &str,
        ws: bool,
    ) -> ResultType<()> {
        let (msg, to_addr) = self.handle_punch_hole_request(addr, ph, key, ws).await?;
        if let Some(addr) = to_addr {
            self.send_to_peer(msg, addr).await?;
        } else {
            self.send_to_tcp_sync(msg, addr).await?;
        }
        Ok(())
    }

    #[inline]
    async fn handle_udp_punch_hole_request(
        &mut self,
        addr: SocketAddr,
        ph: PunchHoleRequest,
        key: &str,
    ) -> ResultType<()> {
        if !ph.webrtc_sdp_offer.is_empty() {
            bail!("WebRTC offers require TCP or WebSocket");
        }
        let (msg, to_addr) = self.handle_punch_hole_request(addr, ph, key, false).await?;
        self.tx
            .send(Data::Msg(msg.into(), to_addr.unwrap_or(addr)))?;
        Ok(())
    }

    fn parse_relay_servers(&mut self, relay_servers: &str) {
        let rs = get_servers(relay_servers, "relay-servers");
        self.relay_servers0 = Arc::new(rs);
        self.relay_servers = self.relay_servers0.clone();
    }

    fn get_relay_server(&self, _pa: IpAddr, _pb: IpAddr) -> String {
        if self.relay_servers.is_empty() {
            return "".to_owned();
        } else if self.relay_servers.len() == 1 {
            return self.relay_servers[0].clone();
        }
        let i = ROTATION_RELAY_SERVER.fetch_add(1, Ordering::SeqCst) % self.relay_servers.len();
        self.relay_servers[i].clone()
    }

    async fn handle_listener(&self, stream: TcpStream, addr: SocketAddr, key: &str, ws: bool) {
        let Ok(permit) = SIGNALING_SLOTS.clone().try_acquire_owned() else {
            return;
        };
        log::debug!("Tcp connection from {:?}, ws: {}", addr, ws);
        let mut rs = self.clone();
        let key = key.to_owned();
        tokio::spawn(async move {
            let _permit = permit;
            allow_err!(rs.handle_listener_inner(stream, addr, &key, ws).await);
        });
    }

    #[inline]
    async fn handle_listener_inner(
        &mut self,
        stream: TcpStream,
        mut addr: SocketAddr,
        key: &str,
        ws: bool,
    ) -> ResultType<()> {
        let mut sink;
        let handshake = Handshake::new();
        let mut receiver = None;
        if ws {
            use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
            #[allow(clippy::result_large_err)] // tungstenite callback fixes this error type.
            let callback = |req: &Request, response: Response| {
                addr = crate::common::websocket_addr(addr, req.headers());
                Ok(response)
            };
            let config = tungstenite::protocol::WebSocketConfig {
                max_message_size: Some(MAX_SIGNAL_BYTES),
                max_frame_size: Some(MAX_SIGNAL_BYTES),
                ..Default::default()
            };
            let ws_stream = timeout(
                5000,
                tokio_tungstenite::accept_hdr_async_with_config(stream, callback, Some(config)),
            )
            .await??;
            let (a, mut b) = ws_stream.split();
            sink = Some(Sink::Wss(SafeWsSink {
                sink: a,
                encrypt: None,
            }));
            while let Ok(Some(Ok(msg))) = timeout(30_000, b.next()).await {
                if let tungstenite::Message::Binary(bytes) = msg {
                    let Ok(msg) = RendezvousMessage::parse_from_bytes(&bytes) else {
                        break;
                    };
                    if !self.handle_tcp(msg, &mut sink, addr, key, ws).await {
                        break;
                    }
                }
            }
        } else {
            let mut codec = BytesCodec::new();
            codec.set_max_packet_length(MAX_SIGNAL_BYTES);
            let (a, mut b) = Framed::new(stream, codec).split();
            sink = Some(Sink::Tss(SafeTcpStreamSink {
                sink: a,
                encrypt: None,
            }));
            // Avoid key exchange if answering on nat helper port
            if !key.is_empty() {
                if let Some(sk) = &self.inner.sk {
                    let mut offer = RendezvousMessage::new();
                    offer.set_key_exchange(handshake.offer(sk)?);
                    Self::send_to_sink(&mut sink, offer).await;
                }
            }
            while let Ok(Some(Ok(mut bytes))) = timeout(30_000, b.next()).await {
                let msg = match prepare_frame(
                    &mut bytes,
                    &mut sink,
                    &mut receiver,
                    &handshake,
                    !key.is_empty(),
                ) {
                    Ok(None) => continue,
                    Ok(Some(msg)) => msg,
                    Err(err) => {
                        log::debug!("Invalid signaling frame from {addr}: {err}");
                        break;
                    }
                };
                if let Some(rendezvous_message::Union::Hc(hc)) = msg.union.as_ref() {
                    if sink.is_none() {
                        break;
                    }
                    if !heartbeat_authorized(&hc.token).await {
                        break;
                    }
                    let mut reply = RendezvousMessage::new();
                    reply.set_register_pk_response(RegisterPkResponse {
                        keep_alive: 20,
                        ..Default::default()
                    });
                    Self::send_to_sink(&mut sink, reply).await;
                    loop {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        if !heartbeat_authorized(&hc.token).await {
                            break;
                        }
                        Self::send_to_sink(&mut sink, RendezvousMessage::new()).await;
                        match timeout(15_000, b.next()).await {
                            Ok(Some(Ok(mut heartbeat))) => {
                                if let Some(cipher) = receiver.as_mut() {
                                    cipher.dec(&mut heartbeat)?;
                                }
                                if !heartbeat.is_empty() {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                    break;
                }
                if !self.handle_tcp(msg, &mut sink, addr, key, ws).await {
                    break;
                }
            }
        }
        if sink.is_none() {
            self.ice_routes.lock().await.remove(&try_into_v4(addr));
            self.tcp_punch.lock().await.remove(&try_into_v4(addr));
            self.ws_map.lock().await.remove(&try_into_v4(addr));
        }
        log::debug!("Tcp connection from {:?} closed", addr);
        Ok(())
    }

    #[inline]
    async fn get_pk(&self, version: &str, id: String) -> ResultType<Bytes> {
        let Some(sk) = self.inner.sk.as_ref().filter(|_| !version.is_empty()) else {
            return Ok(Bytes::new());
        };
        let Some(peer) = self.pm.get(&id).await? else {
            return Ok(Bytes::new());
        };
        let key = hbb_common::message_proto::IdPk {
            id,
            pk: peer.read().await.pk.clone(),
            ..Default::default()
        };
        Ok(sign::sign(&key.write_to_bytes()?, sk).into())
    }

    #[inline]
    fn get_server_sk(key: &str) -> (String, Option<sign::SecretKey>) {
        let mut out_sk = None;
        let mut key = key.to_owned();
        if let Ok(sk) = base64::decode(&key) {
            if sk.len() == sign::SECRETKEYBYTES {
                log::info!("The key is a crypto private key");
                key = base64::encode(&sk[(sign::SECRETKEYBYTES / 2)..]);
                let mut tmp = [0u8; sign::SECRETKEYBYTES];
                tmp[..].copy_from_slice(&sk);
                out_sk = Some(sign::SecretKey(tmp));
            }
        }

        if key.is_empty() || key == "-" || key == "_" {
            let (pk, sk) = crate::common::gen_sk(0);
            out_sk = sk;
            if !key.is_empty() {
                key = pk;
            }
        }

        if !key.is_empty() {
            log::info!("Key: {}", key);
        }
        (key, out_sk)
    }

    #[inline]
    fn is_lan(&self, addr: SocketAddr) -> bool {
        if let Some(network) = &self.inner.mask {
            match addr {
                SocketAddr::V4(v4_socket_addr) => {
                    return network.contains(*v4_socket_addr.ip());
                }

                SocketAddr::V6(v6_socket_addr) => {
                    if let Some(v4_addr) = v6_socket_addr.ip().to_ipv4() {
                        return network.contains(v4_addr);
                    }
                }
            }
        }
        false
    }
}

async fn check_relay_servers(rs0: Arc<RelayServers>, tx: Sender) {
    let mut futs = Vec::new();
    let rs = Arc::new(Mutex::new(Vec::new()));
    for x in rs0.iter() {
        let mut host = x.to_owned();
        if !host.contains(':') {
            host = format!("{}:{}", host, config::RELAY_PORT);
        }
        let rs = rs.clone();
        let x = x.clone();
        futs.push(tokio::spawn(async move {
            if FramedStream::new(&host, None, CHECK_RELAY_TIMEOUT)
                .await
                .is_ok()
            {
                rs.lock().await.push(x);
            }
        }));
    }
    join_all(futs).await;
    log::debug!("check_relay_servers");
    let rs = std::mem::take(&mut *rs.lock().await);
    if !rs.is_empty() {
        tx.send(Data::RelayServers(rs)).ok();
    }
}

// temp solution to solve udp socket failure
async fn test_hbbs(addr: SocketAddr) -> ResultType<()> {
    let mut addr = addr;
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        });
    }

    let mut socket = FramedSocket::new(config::Config::get_any_listen_addr(addr.is_ipv4())).await?;
    let mut msg_out = RendezvousMessage::new();
    msg_out.set_register_peer(RegisterPeer {
        id: "(:test_hbbs:)".to_owned(),
        ..Default::default()
    });
    let mut last_time_recv = Instant::now();

    let mut timer = interval(Duration::from_secs(1));
    loop {
        tokio::select! {
          _ = timer.tick() => {
              if last_time_recv.elapsed().as_secs() > 12 {
                  bail!("Timeout of test_hbbs");
              }
              socket.send(&msg_out, addr).await?;
          }
          Some(Ok((bytes, _))) = socket.next() => {
              if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {
                 log::trace!("Recv {:?} of test_hbbs", msg_in);
                 last_time_recv = Instant::now();
              }
          }
        }
    }
}

async fn create_udp_listener(port: i32, rmem: usize) -> ResultType<FramedSocket> {
    let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port as _);
    if let Ok(s) = FramedSocket::new_reuse(&addr, true, rmem).await {
        log::debug!("listen on udp {:?}", s.local_addr());
        return Ok(s);
    }
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port as _);
    let s = FramedSocket::new_reuse(&addr, true, rmem).await?;
    log::debug!("listen on udp {:?}", s.local_addr());
    Ok(s)
}

#[inline]
async fn create_tcp_listener(port: i32) -> ResultType<TcpListener> {
    let s = listen_any(port as _).await?;
    log::debug!("listen on tcp {:?}", s.local_addr());
    Ok(s)
}

async fn heartbeat_authorized(token: &str) -> bool {
    if crate::api_bridge::configured() {
        crate::api_bridge::authorize("", token, "", true, &[], &[])
            .await
            .is_ok()
    } else {
        jwt::verify_token(token).is_ok()
    }
}

fn prepare_frame(
    bytes: &mut BytesMut,
    sink: &mut Option<Sink>,
    receiver: &mut Option<Encrypt>,
    handshake: &Handshake,
    offered: bool,
) -> ResultType<Option<RendezvousMessage>> {
    if let Some(cipher) = receiver.as_mut() {
        cipher.dec(bytes)?;
    }
    let msg = RendezvousMessage::parse_from_bytes(bytes)?;
    if let Some(rendezvous_message::Union::KeyExchange(response)) = msg.union.as_ref() {
        if !offered || receiver.is_some() {
            bail!("Unexpected key exchange");
        }
        let (send, recv) = handshake.accept(response)?;
        match sink.as_mut() {
            Some(Sink::Tss(s)) => s.encrypt = Some(send),
            Some(Sink::Wss(s)) => s.encrypt = Some(send),
            None => bail!("Key exchange after connection handoff"),
        }
        *receiver = Some(recv);
        return Ok(None);
    }
    let needs_encryption = match msg.union.as_ref() {
        Some(rendezvous_message::Union::HttpProxyRequest(_))
        | Some(rendezvous_message::Union::Hc(_)) => true,
        Some(rendezvous_message::Union::PunchHoleRequest(ph)) => !ph.webrtc_sdp_offer.is_empty(),
        Some(rendezvous_message::Union::PunchHoleSent(ph)) => !ph.webrtc_sdp_answer.is_empty(),
        Some(rendezvous_message::Union::RelayResponse(rr)) => !rr.webrtc_sdp_answer.is_empty(),
        Some(rendezvous_message::Union::IceCandidate(_)) => true,
        _ => false,
    };
    if needs_encryption && receiver.is_none() {
        bail!("This request requires encrypted TCP signaling");
    }
    Ok(Some(msg))
}
