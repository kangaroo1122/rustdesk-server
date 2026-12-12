use super::registry::registry_error;
use super::*;

impl RendezvousServer {
    pub(super) async fn check_cmd(&self, cmd: &str) -> String {
        use std::fmt::Write as _;

        let mut res = String::new();
        let mut fds = cmd.split_whitespace();
        match fds.next() {
            Some("h") => {
                res = format!(
                    "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
                    "relay-servers(rs) <separated by ,>",
                    "ip-blocker(ib) [<ip>|<number>] [-]",
                    "ip-changes(ic) [<id>|<number>] [-]",
                    "punch-requests(pr) [<number>] [-]",
                    "always-use-relay(aur) [Y|N]",
                    "test-geo(tg) <ip1> <ip2>",
                    "must-login(ml) [Y|N]",
                )
            }
            Some("relay-servers" | "rs") => {
                if let Some(rs) = fds.next() {
                    self.tx.send(Data::RelayServers0(rs.to_owned())).ok();
                } else {
                    for ip in self.relay_servers.iter() {
                        let _ = writeln!(res, "{ip}");
                    }
                }
            }
            Some("ip-blocker" | "ib") => {
                let mut lock = IP_BLOCKER.lock().await;
                lock.retain(|&_, (a, b)| {
                    a.1.elapsed().as_secs() <= IP_BLOCK_DUR
                        || b.1.elapsed().as_secs() <= DAY_SECONDS
                });
                res = format!("{}\n", lock.len());
                let ip = fds.next();
                let mut start = ip.map(|x| x.parse::<i32>().unwrap_or(-1)).unwrap_or(-1);
                if start < 0 {
                    if let Some(ip) = ip {
                        if let Some((a, b)) = lock.get(ip) {
                            let _ = writeln!(
                                res,
                                "{}/{}s {}/{}s",
                                a.0,
                                a.1.elapsed().as_secs(),
                                b.0.len(),
                                b.1.elapsed().as_secs()
                            );
                        }
                        if fds.next() == Some("-") {
                            lock.remove(ip);
                        }
                    } else {
                        start = 0;
                    }
                }
                if start >= 0 {
                    let mut it = lock.iter();
                    for i in 0..(start + 10) {
                        let x = it.next();
                        if x.is_none() {
                            break;
                        }
                        if i < start {
                            continue;
                        }
                        if let Some((ip, (a, b))) = x {
                            let _ = writeln!(
                                res,
                                "{}: {}/{}s {}/{}s",
                                ip,
                                a.0,
                                a.1.elapsed().as_secs(),
                                b.0.len(),
                                b.1.elapsed().as_secs()
                            );
                        }
                    }
                }
            }
            Some("ip-changes" | "ic") => {
                let mut lock = IP_CHANGES.lock().await;
                lock.retain(|&_, v| v.0.elapsed().as_secs() < IP_CHANGE_DUR_X2 && v.1.len() > 1);
                res = format!("{}\n", lock.len());
                let id = fds.next();
                let mut start = id.map(|x| x.parse::<i32>().unwrap_or(-1)).unwrap_or(-1);
                if !(0..=10_000_000).contains(&start) {
                    if let Some(id) = id {
                        if let Some((tm, ips)) = lock.get(id) {
                            let _ = writeln!(res, "{}s {:?}", tm.elapsed().as_secs(), ips);
                        }
                        if fds.next() == Some("-") {
                            lock.remove(id);
                        }
                    } else {
                        start = 0;
                    }
                }
                if start >= 0 {
                    let mut it = lock.iter();
                    for i in 0..(start + 10) {
                        let x = it.next();
                        if x.is_none() {
                            break;
                        }
                        if i < start {
                            continue;
                        }
                        if let Some((id, (tm, ips))) = x {
                            let _ = writeln!(res, "{}: {}s {:?}", id, tm.elapsed().as_secs(), ips,);
                        }
                    }
                }
            }
            Some("punch-requests" | "pr") => {
                let mut requests = PUNCH_REQS.lock().await;
                requests.retain(|entry| entry.tm.elapsed().as_secs() < PUNCH_REQ_TTL_SECS);
                let arg = fds.next();
                if arg == Some("-") {
                    requests.clear();
                } else {
                    let start = arg
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(0);
                    for entry in requests.iter().skip(start).take(10) {
                        let age = entry.tm.elapsed();
                        let timestamp = std::time::SystemTime::now()
                            .checked_sub(age)
                            .map(chrono::DateTime::<chrono::Utc>::from)
                            .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                            .unwrap_or_default();
                        let _ = writeln!(
                            res,
                            "{} {} -> {}@{}",
                            timestamp, entry.from_ip, entry.to_id, entry.to_ip
                        );
                    }
                }
            }
            Some("always-use-relay" | "aur") => {
                if let Some(rs) = fds.next() {
                    ALWAYS_USE_RELAY.store(rs.eq_ignore_ascii_case("Y"), Ordering::SeqCst);
                } else {
                    let _ = writeln!(
                        res,
                        "ALWAYS_USE_RELAY: {:?}",
                        ALWAYS_USE_RELAY.load(Ordering::SeqCst)
                    );
                }
            }
            Some("test-geo" | "tg") => {
                if let Some(rs) = fds.next() {
                    if let Ok(a) = rs.parse::<IpAddr>() {
                        if let Some(rs) = fds.next() {
                            if let Ok(b) = rs.parse::<IpAddr>() {
                                res = format!("{:?}", self.get_relay_server(a, b));
                            }
                        } else {
                            res = format!("{:?}", self.get_relay_server(a, a));
                        }
                    }
                }
            }
            Some("must-login" | "ml") => {
                if let Some(rs) = fds.next() {
                    MUST_LOGIN.store(rs.eq_ignore_ascii_case("Y"), Ordering::SeqCst);
                } else {
                    let _ = writeln!(res, "MUST_LOGIN: {:?}", MUST_LOGIN.load(Ordering::SeqCst));
                }
            }
            Some("registry-v1") => {
                return self.check_registry_cmd(fds.next()).await;
            }
            _ => {}
        }
        res
    }

    pub(super) async fn handle_listener2(&self, stream: TcpStream, addr: SocketAddr) {
        let mut rs = self.clone();
        let ip = try_into_v4(addr).ip();
        if ip.is_loopback() {
            tokio::spawn(async move {
                let mut stream = stream;
                let mut request = Vec::new();
                let mut chunk = [0_u8; 512];
                loop {
                    let wait_ms = if request.is_empty() { 1000 } else { 100 };
                    match timeout(wait_ms, stream.read(&mut chunk)).await {
                        Ok(Ok(0)) => break,
                        Ok(Ok(n)) => {
                            request.extend_from_slice(&chunk[..n]);
                            if request.len() > MANAGEMENT_REQUEST_LIMIT || request.contains(&b'\n')
                            {
                                break;
                            }
                            let prefix = b"registry-v1 ";
                            if !prefix.starts_with(&request) && !request.starts_with(prefix) {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                let response = if request.len() > MANAGEMENT_REQUEST_LIMIT {
                    registry_error("REQUEST_TOO_LARGE", "Registry request is too large")
                } else if let Some(newline) = request.iter().position(|byte| *byte == b'\n') {
                    match std::str::from_utf8(&request[..newline]) {
                        Ok(data) => rs.check_cmd(data).await,
                        Err(_) => registry_error("INVALID_REQUEST", "Invalid registry request"),
                    }
                } else {
                    match std::str::from_utf8(&request) {
                        Ok(data) => rs.check_cmd(data).await,
                        Err(_) => String::new(),
                    }
                };
                let response = if response.len() > MANAGEMENT_RESPONSE_LIMIT {
                    registry_error("RESPONSE_TOO_LARGE", "Registry response is too large")
                } else {
                    response
                };
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    stream.shutdown().await.ok();
                }
            });
            return;
        }
        let stream = FramedStream::from(stream, addr);
        tokio::spawn(async move {
            let mut stream = stream;
            if let Some(Ok(bytes)) = stream.next_timeout(30_000).await {
                if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {
                    match msg_in.union {
                        Some(rendezvous_message::Union::TestNatRequest(_)) => {
                            let mut msg_out = RendezvousMessage::new();
                            msg_out.set_test_nat_response(TestNatResponse {
                                port: addr.port() as _,
                                ..Default::default()
                            });
                            stream.send(&msg_out).await.ok();
                        }
                        Some(rendezvous_message::Union::OnlineRequest(or)) => {
                            allow_err!(rs.handle_online_request(&mut stream, or.peers).await);
                        }
                        _ => {}
                    }
                }
            }
        });
    }
}
