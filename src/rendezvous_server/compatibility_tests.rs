use super::*;
use crate::handshake::tests::client_response;
use hbb_common::rendezvous_proto as legacy;

async fn server() -> (
    RendezvousServer,
    Receiver,
    sign::PublicKey,
    std::path::PathBuf,
) {
    let path =
        std::env::temp_dir().join(format!("hbbs-signaling-{}.sqlite3", uuid::Uuid::new_v4()));
    let db = crate::database::Database::new(path.to_str().unwrap())
        .await
        .unwrap();
    db.insert_peer("peer123", b"uuid", &[7; 32], "{}")
        .await
        .unwrap();
    let pm = PeerMap::with_database(db);
    assert!(pm.get("peer123").await.unwrap().is_some());
    let (tx, rx) = mpsc::unbounded_channel();
    let (pk, sk) = sign::gen_keypair();
    let server = RendezvousServer {
        tcp_punch: Default::default(),
        ice_routes: Default::default(),
        pm,
        tx,
        relay_servers: Arc::new(vec!["relay.example".into()]),
        relay_servers0: Default::default(),
        rendezvous_servers: Default::default(),
        inner: Arc::new(Inner {
            serial: 0,
            version: String::new(),
            software_url: String::new(),
            mask: None,
            local_ip: String::new(),
            sk: Some(sk),
        }),
        ws_map: Default::default(),
    };
    assert!(
        !server
            .pm
            .update_registration_addr("peer123", "127.0.0.1:21116".parse().unwrap())
            .await
            .0
    );
    (server, rx, pk, path)
}

async fn connect(
    server: &RendezvousServer,
    signing_pk: &sign::PublicKey,
    version: u32,
) -> (
    Framed<TcpStream, BytesCodec>,
    Encrypt,
    Encrypt,
    tokio::task::JoinHandle<ResultType<()>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (accepted, addr) = listener.accept().await.unwrap();
    let mut server = server.clone();
    let key = base64::encode(signing_pk.0);
    let task = tokio::spawn(async move {
        server
            .handle_listener_inner(accepted, addr, &key, false)
            .await
    });
    let mut stream = Framed::new(stream, BytesCodec::new());
    let bytes = timeout(2000, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let offer = RendezvousMessage::parse_from_bytes(&bytes).unwrap();
    let (response, tx, rx) = client_response(offer.key_exchange(), signing_pk, version);
    let mut msg = RendezvousMessage::new();
    msg.set_key_exchange(response);
    stream
        .send(msg.write_to_bytes().unwrap().into())
        .await
        .unwrap();
    (stream, tx, rx, task)
}

async fn receive(
    stream: &mut Framed<TcpStream, BytesCodec>,
    cipher: &mut Encrypt,
) -> RendezvousMessage {
    let mut bytes = timeout(2000, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    cipher.dec(&mut bytes).unwrap();
    RendezvousMessage::parse_from_bytes(&bytes).unwrap()
}

#[test]
fn api_admission_does_not_block_udp_and_rename_uses_registered_key() {
    // Environment configuration is process-wide: isolate this test from parallel legacy tests.
    const CHILD: &str = "HBBS_API_REVIEW_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "rendezvous_server::compatibility_tests::api_admission_does_not_block_udp_and_rename_uses_registered_key", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("RUSTDESK_API_INTERNAL_URL")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    run_api_admission_test();
}

#[tokio::main(flavor = "current_thread")]
async fn run_api_admission_test() {
    use axum::{routing::post, Json, Router};
    let (mut server, mut deliveries, _, path) = server().await;
    server.check_cmd("aur Y").await;
    assert!(ALWAYS_USE_RELAY.load(Ordering::SeqCst));
    server.check_cmd("aur N").await;
    assert!(!ALWAYS_USE_RELAY.load(Ordering::SeqCst));
    assert!(deliveries.try_recv().is_err());
    let started = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(Semaphore::new(0));
    let notify = started.clone();
    let wait = gate.clone();
    fn expected_identity(body: &serde_json::Value) -> bool {
        body["pk"] == base64::encode([7; 32]) && body["uuid"] == base64::encode(b"uuid")
    }
    let admission = post(move |Json(body): Json<serde_json::Value>| {
        let notify = notify.clone();
        let wait = wait.clone();
        async move {
            notify.notify_one();
            wait.acquire().await.unwrap().forget();
            Json(serde_json::json!({"allowed": expected_identity(&body)}))
        }
    });
    let authorize = post(|Json(body): Json<serde_json::Value>| async move {
        if body["id"] == "" {
            return Json(
                serde_json::json!({"allowed":body["must_login"] == true && body["token"] == "valid"}),
            );
        }
        Json(serde_json::json!({
            "allowed": expected_identity(&body),
            "permissions":1,
            "conn_audit_ref":"test-ref"
        }))
    });
    let app = Router::new()
        .route("/api/internal/client/admission", admission)
        .route("/api/internal/client/authorize", authorize);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::env::set_var(
        "RUSTDESK_API_INTERNAL_URL",
        format!("http://{}", listener.local_addr().unwrap()),
    );
    std::env::set_var(
        "RUSTDESK_API_CLIENT_COMPATIBILITY_INTERNAL_SECRET",
        "s".repeat(32),
    );
    crate::api_bridge::validate_config().unwrap();
    let http = tokio::spawn(
        axum::Server::from_tcp(listener)
            .unwrap()
            .serve(app.into_make_service()),
    );
    assert!(heartbeat_authorized("valid").await);
    assert!(!heartbeat_authorized("invalid").await);
    let mut udp = create_udp_listener(0, 0).await.unwrap();
    let mut request = RendezvousMessage::new();
    request.set_register_peer(RegisterPeer {
        id: "peer123".into(),
        ..Default::default()
    });
    let bytes = BytesMut::from(request.write_to_bytes().unwrap().as_slice());
    timeout(
        500,
        server.handle_udp(&bytes, "127.0.0.1:21116".parse().unwrap(), &mut udp, ""),
    )
    .await
    .unwrap()
    .unwrap();
    timeout(2000, started.notified()).await.unwrap();
    assert!(
        deliveries.try_recv().is_err(),
        "API request should still be waiting"
    );
    gate.add_permits(10);
    let Data::Msg(reply, _) = timeout(2000, deliveries.recv()).await.unwrap().unwrap() else {
        panic!("expected registration response")
    };
    assert!(!reply.register_peer_response().request_pk);
    let policy = server
        .authorize_connection("peer123", "", "switch")
        .await
        .unwrap();
    assert_eq!(policy.permissions, 1);
    for _ in 0..2 {
        assert_eq!(
            server
                .handle_register_pk(
                    RegisterPk {
                        old_id: "peer123".into(),
                        id: "renamed123".into(),
                        uuid: Bytes::from_static(b"uuid"),
                        ..Default::default()
                    },
                    "127.0.0.1:21116".parse().unwrap(),
                    false
                )
                .await
                .unwrap(),
            register_pk_response::Result::OK
        );
    }
    assert!(server.pm.get("peer123").await.unwrap().is_none());
    assert_eq!(
        server
            .pm
            .get("renamed123")
            .await
            .unwrap()
            .unwrap()
            .read()
            .await
            .pk
            .as_ref(),
        &[7; 32]
    );
    http.abort();
    drop(server);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn relay_preserves_legacy_empty_key_and_discards_controller_policy() {
    let (server, mut deliveries, pk, path) = server().await;
    for version in [0, 1] {
        let (mut stream, mut tx, mut rx, task) = connect(&server, &pk, version).await;
        let mut message = RendezvousMessage::new();
        message.set_request_relay(RequestRelay {
            id: "peer123".into(),
            control_permissions: Some(ControlPermissions {
                permissions: 2,
                ..Default::default()
            })
            .into(),
            controlled_context: Some(ControlledContext {
                conn_audit_ref: "forged".into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        });
        stream
            .send(tx.enc(&message.write_to_bytes().unwrap()).into())
            .await
            .unwrap();
        let Data::Msg(forwarded, _) = timeout(2000, deliveries.recv()).await.unwrap().unwrap()
        else {
            panic!("expected relay request")
        };
        assert!(forwarded.has_request_relay());
        assert!(forwarded.request_relay().control_permissions.is_none());
        assert!(forwarded.request_relay().controlled_context.is_none());
        message.mut_request_relay().licence_key = "wrong".into();
        stream
            .send(tx.enc(&message.write_to_bytes().unwrap()).into())
            .await
            .unwrap();
        let reply = receive(&mut stream, &mut rx).await;
        assert!(!reply.relay_response().refuse_reason.is_empty());
        task.await.unwrap().unwrap();
    }
    drop(server);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn encrypted_offer_answer_and_trickle_survive_sink_handoff() {
    let (mut server, mut deliveries, pk, path) = server().await;
    for version in [0, 1] {
        let (mut controller, mut tx, mut rx, task) = connect(&server, &pk, version).await;
        let controller_addr = controller.get_ref().local_addr().unwrap();
        let mut msg = RendezvousMessage::new();
        msg.set_punch_hole_request(PunchHoleRequest {
            id: "peer123".into(),
            licence_key: base64::encode(pk.0),
            version: "1.5.0".into(),
            webrtc_sdp_offer: format!(
                "webrtc://{}",
                base64::encode(
                    r#"{"type":"offer","sdp":"v=0\r\na=fingerprint:sha-256 AA:BB\r\n"}"#
                )
            ),
            ..Default::default()
        });
        controller
            .send(tx.enc(&msg.write_to_bytes().unwrap()).into())
            .await
            .unwrap();
        let Data::Msg(offer, _) = timeout(2000, deliveries.recv()).await.unwrap().unwrap() else {
            panic!("Expected offer");
        };
        assert!(!offer.punch_hole().webrtc_sdp_offer.is_empty());
        assert_eq!(
            AddrMangle::decode(&offer.punch_hole().socket_addr),
            controller_addr
        );
        let (mut answerer, mut answer_tx, _, answer_task) = connect(&server, &pk, version).await;
        msg.set_punch_hole_sent(PunchHoleSent {
            socket_addr: AddrMangle::encode(controller_addr).into(),
            id: "peer123".into(),
            version: "1.5.0".into(),
            webrtc_sdp_answer: "webrtc://answer".into(),
            ..Default::default()
        });
        answerer
            .send(answer_tx.enc(&msg.write_to_bytes().unwrap()).into())
            .await
            .unwrap();
        let answer = receive(&mut controller, &mut rx).await;
        assert_eq!(
            answer.punch_hole_response().webrtc_sdp_answer,
            "webrtc://answer"
        );
        timeout(2000, answer_task).await.unwrap().unwrap().unwrap();
        let (mut ice_sender, mut ice_tx, _, ice_task) = connect(&server, &pk, version).await;
        for candidate in ["first", "second"] {
            msg.set_ice_candidate(IceCandidate {
                id: "peer123".into(),
                session_key: "sha-256 AA:BB".into(),
                candidate: candidate.into(),
                ..Default::default()
            });
            controller
                .send(tx.enc(&msg.write_to_bytes().unwrap()).into())
                .await
                .unwrap();
            let Data::Msg(delivery, _) = timeout(2000, deliveries.recv()).await.unwrap().unwrap()
            else {
                panic!("Expected candidate");
            };
            assert_eq!(delivery.ice_candidate().candidate, candidate);
            msg.set_ice_candidate(IceCandidate {
                socket_addr: AddrMangle::encode(controller_addr).into(),
                session_key: "sha-256 AA:BB".into(),
                candidate: candidate.into(),
                ..Default::default()
            });
            ice_sender
                .send(ice_tx.enc(&msg.write_to_bytes().unwrap()).into())
                .await
                .unwrap();
            assert_eq!(
                receive(&mut controller, &mut rx)
                    .await
                    .ice_candidate()
                    .candidate,
                candidate
            );
        }
        // With UDP punching enabled, the answer arrives on hbbs UDP but must go
        // back to the controller's encrypted TCP stream, not its TCP port over UDP.
        let mut udp = FramedSocket::new("127.0.0.1:0").await.unwrap();
        server
            .handle_hole_sent(
                PunchHoleSent {
                    socket_addr: AddrMangle::encode(controller_addr).into(),
                    id: "peer123".into(),
                    version: "1.5.0".into(),
                    webrtc_sdp_answer: "webrtc://udp-answer".into(),
                    ..Default::default()
                },
                "127.0.0.1:21116".parse().unwrap(),
                Some(&mut udp),
            )
            .await
            .unwrap();
        let answer = receive(&mut controller, &mut rx).await;
        assert!(answer.punch_hole_response().is_udp);
        assert_eq!(
            answer.punch_hole_response().webrtc_sdp_answer,
            "webrtc://udp-answer"
        );
        // A response without an SDP still reaches legacy fallback consumers.
        server
            .handle_hole_sent(
                PunchHoleSent {
                    socket_addr: AddrMangle::encode(controller_addr).into(),
                    id: "peer123".into(),
                    version: "1.4.9".into(),
                    ..Default::default()
                },
                "127.0.0.1:21116".parse().unwrap(),
                None,
            )
            .await
            .unwrap();
        let fallback = receive(&mut controller, &mut rx).await;
        let legacy =
            legacy::RendezvousMessage::parse_from_bytes(&fallback.write_to_bytes().unwrap())
                .unwrap();
        assert!(!legacy.punch_hole_response().pk.is_empty());
        drop(controller);
        timeout(2000, task).await.unwrap().unwrap().unwrap();
        assert!(!server.ice_routes.lock().await.has(&controller_addr));
        assert!(!server.tcp_punch.lock().await.contains_key(&controller_addr));
        drop(ice_sender);
        timeout(2000, ice_task).await.unwrap().unwrap().unwrap();
    }
    drop(server);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn old_client_keeps_lan_path_and_invalid_key_creates_no_route() {
    let (mut server, _, pk, path) = server().await;
    let mut legacy = legacy::RendezvousMessage::new();
    legacy.set_punch_hole_request(legacy::PunchHoleRequest {
        id: "peer123".into(),
        licence_key: base64::encode(pk.0),
        version: "1.4.9".into(),
        ..Default::default()
    });
    let request = RendezvousMessage::parse_from_bytes(&legacy.write_to_bytes().unwrap()).unwrap();
    let addr = "127.0.0.1:12345".parse().unwrap();
    let (response, target) = server
        .handle_punch_hole_request(
            addr,
            request.punch_hole_request().clone(),
            &base64::encode(pk.0),
            false,
        )
        .await
        .unwrap();
    assert!(target.is_some());
    assert!(
        legacy::RendezvousMessage::parse_from_bytes(&response.write_to_bytes().unwrap())
            .unwrap()
            .has_fetch_local_addr()
    );
    assert!(!server.ice_routes.lock().await.has(&addr));
    let mut request = request.punch_hole_request().clone();
    request.licence_key.clear();
    let (response, target) = server
        .handle_punch_hole_request(addr, request, &base64::encode(pk.0), false)
        .await
        .unwrap();
    assert!(target.is_none());
    assert_eq!(
        response.punch_hole_response().failure.enum_value().unwrap(),
        punch_hole_response::Failure::LICENSE_MISMATCH
    );
    drop(server);
    std::fs::remove_file(path).unwrap();
}
#[tokio::test]
async fn udp_nat_probe_returns_observed_port_and_config() {
    let (mut server, _deliveries, _pk, path) = server().await;
    Arc::make_mut(&mut server.inner).serial = 7;
    server.rendezvous_servers = Arc::new(vec!["rendezvous.example".into()]);
    let mut socket = FramedSocket::new("127.0.0.1:0").await.unwrap();
    let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = client.local_addr().unwrap();
    for serial in [0, 7, 8] {
        // Legacy and current clients share the NAT probe wire format.
        let mut request = legacy::RendezvousMessage::new();
        request.set_test_nat_request(legacy::TestNatRequest {
            serial,
            ..Default::default()
        });
        client
            .send_to(
                &request.write_to_bytes().unwrap(),
                socket.local_addr().unwrap(),
            )
            .await
            .unwrap();
        let (bytes, source) = timeout(2000, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        server
            .handle_udp(&bytes, source.into(), &mut socket, "")
            .await
            .unwrap();
        let mut bytes = [0u8; 2048];
        let (len, _) = timeout(2000, client.recv_from(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        let response = legacy::RendezvousMessage::parse_from_bytes(&bytes[..len]).unwrap();
        assert!(response.has_test_nat_response());
        let response = response.test_nat_response();
        assert_eq!(response.port, addr.port() as i32);
        assert_eq!(response.cu.is_some(), serial < 7);
        if serial < 7 {
            assert_eq!(response.cu.serial, 7);
            assert_eq!(response.cu.rendezvous_servers, vec!["rendezvous.example"]);
        }
    }
    drop(server);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn ipv6_addresses_survive_lan_and_wan_rendezvous() {
    let (mut server, mut deliveries, pk, path) = server().await;
    let controller_v6 = "[2001:db8:1::10]:45678".parse().unwrap();
    let peer_v6 = "[2001:db8:2::20]:56789".parse().unwrap();
    let local_v4 = "192.168.1.20:34567".parse().unwrap();
    // v0 is the old client's handshake; v1 is the 1.5.0 client's handshake.
    // Also cover peers which provide no IPv6 address at all.
    for version in [0, 1] {
        for with_ipv6 in [false, true] {
            let sent_v6: Bytes = if with_ipv6 {
                AddrMangle::encode(controller_v6).into()
            } else {
                Bytes::new()
            };
            let reply_v6: Bytes = if with_ipv6 {
                AddrMangle::encode(peer_v6).into()
            } else {
                Bytes::new()
            };
            for same_lan in [true, false] {
                let registered = if same_lan {
                    "127.0.0.1:21116"
                } else {
                    "127.0.0.2:21116"
                }
                .parse()
                .unwrap();
                assert!(!server
                    .update_addr("peer123".into(), registered)
                    .await
                    .unwrap());
                let (mut controller, mut tx, mut rx, task) = connect(&server, &pk, version).await;
                let controller_addr = controller.get_ref().local_addr().unwrap();
                let mut request = RendezvousMessage::new();
                request.set_punch_hole_request(PunchHoleRequest {
                    id: "peer123".into(),
                    licence_key: base64::encode(pk.0),
                    version: "1.4.9".into(),
                    socket_addr_v6: sent_v6.clone(),
                    ..Default::default()
                });
                controller
                    .send(tx.enc(&request.write_to_bytes().unwrap()).into())
                    .await
                    .unwrap();
                let Data::Msg(forwarded, target) =
                    timeout(2000, deliveries.recv()).await.unwrap().unwrap()
                else {
                    panic!("Expected rendezvous request");
                };
                assert_eq!(target, registered);
                let forwarded = legacy::RendezvousMessage::parse_from_bytes(
                    &forwarded.write_to_bytes().unwrap(),
                )
                .unwrap();
                if same_lan {
                    assert!(forwarded.has_fetch_local_addr());
                    assert_eq!(forwarded.fetch_local_addr().socket_addr_v6, sent_v6);
                    server
                        .handle_local_addr(
                            LocalAddr {
                                socket_addr: AddrMangle::encode(controller_addr).into(),
                                local_addr: AddrMangle::encode(local_v4).into(),
                                socket_addr_v6: reply_v6.clone(),
                                id: "peer123".into(),
                                version: "1.4.9".into(),
                                relay_server: "relay.example".into(),
                                ..Default::default()
                            },
                            registered,
                            None,
                        )
                        .await
                        .unwrap();
                } else {
                    assert!(forwarded.has_punch_hole());
                    assert_eq!(forwarded.punch_hole().socket_addr_v6, sent_v6);
                    server
                        .handle_hole_sent(
                            PunchHoleSent {
                                socket_addr: AddrMangle::encode(controller_addr).into(),
                                socket_addr_v6: reply_v6.clone(),
                                id: "peer123".into(),
                                version: "1.4.9".into(),
                                relay_server: "relay.example".into(),
                                ..Default::default()
                            },
                            registered,
                            None,
                        )
                        .await
                        .unwrap();
                }
                let response = receive(&mut controller, &mut rx).await;
                let response = legacy::RendezvousMessage::parse_from_bytes(
                    &response.write_to_bytes().unwrap(),
                )
                .unwrap();
                let response = response.punch_hole_response();
                assert_eq!(response.socket_addr_v6, reply_v6);
                if with_ipv6 {
                    assert_eq!(AddrMangle::decode(&response.socket_addr_v6), peer_v6);
                }
                assert_eq!(
                    AddrMangle::decode(&response.socket_addr),
                    if same_lan { local_v4 } else { registered }
                );
                assert_eq!(response.is_local(), same_lan);
                assert_eq!(response.relay_server, "relay.example");
                assert!(!response.pk.is_empty());
                drop(controller);
                timeout(2000, task).await.unwrap().unwrap().unwrap();
            }
        }
    }
    drop(server);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn websocket_registration_stays_available_for_offers_candidates_and_heartbeats() {
    let (server, _, pk, path) = server().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let mut rs = server.clone();
    let key = base64::encode(pk.0);
    let peer_task = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        rs.handle_listener_inner(stream, addr, &key, true).await
    });
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let mut msg = RendezvousMessage::new();
    msg.set_register_pk(RegisterPk {
        id: "peer123".into(),
        uuid: Bytes::from_static(b"uuid"),
        pk: vec![7; 32].into(),
        ..Default::default()
    });
    ws.send(tungstenite::Message::Binary(msg.write_to_bytes().unwrap()))
        .await
        .unwrap();
    let reply = timeout(2000, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    assert_eq!(
        RendezvousMessage::parse_from_bytes(&reply)
            .unwrap()
            .register_pk_response()
            .result
            .enum_value()
            .unwrap(),
        register_pk_response::Result::OK
    );
    let (mut controller, mut tx, _, task) = connect(&server, &pk, 1).await;
    msg.set_punch_hole_request(PunchHoleRequest {
        id: "peer123".into(),
        licence_key: base64::encode(pk.0),
        version: "1.5.0".into(),
        webrtc_sdp_offer: format!(
            "webrtc://{}",
            base64::encode(r#"{"type":"offer","sdp":"a=fingerprint:sha-256 CC:DD\r\n"}"#)
        ),
        ..Default::default()
    });
    controller
        .send(tx.enc(&msg.write_to_bytes().unwrap()).into())
        .await
        .unwrap();
    let reply = timeout(2000, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    assert!(RendezvousMessage::parse_from_bytes(&reply)
        .unwrap()
        .has_punch_hole());
    msg.set_ice_candidate(IceCandidate {
        id: "peer123".into(),
        session_key: "sha-256 CC:DD".into(),
        candidate: "candidate".into(),
        ..Default::default()
    });
    controller
        .send(tx.enc(&msg.write_to_bytes().unwrap()).into())
        .await
        .unwrap();
    let reply = timeout(2000, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    assert!(RendezvousMessage::parse_from_bytes(&reply)
        .unwrap()
        .has_ice_candidate());
    for _ in 0..2 {
        msg.set_register_peer(RegisterPeer {
            id: "peer123".into(),
            ..Default::default()
        });
        ws.send(tungstenite::Message::Binary(msg.write_to_bytes().unwrap()))
            .await
            .unwrap();
        let reply = timeout(2000, ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data();
        assert!(RendezvousMessage::parse_from_bytes(&reply)
            .unwrap()
            .has_register_peer_response());
    }
    ws.close(None).await.unwrap();
    timeout(2000, peer_task).await.unwrap().unwrap().unwrap();
    assert!(server.ws_map.lock().await.is_empty());
    drop(controller);
    timeout(2000, task).await.unwrap().unwrap().unwrap();
    drop(server);
    std::fs::remove_file(path).unwrap();
}
