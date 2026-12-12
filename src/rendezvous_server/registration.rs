use super::*;

impl RendezvousServer {
    pub(super) fn config_update(&self, serial: i32) -> Option<ConfigUpdate> {
        (self.inner.serial > serial).then(|| ConfigUpdate {
            serial: self.inner.serial,
            rendezvous_servers: (*self.rendezvous_servers).clone(),
            ..Default::default()
        })
    }

    pub(super) async fn registration_replies(
        &mut self,
        rp: RegisterPeer,
        addr: SocketAddr,
    ) -> Vec<RendezvousMessage> {
        if rp.id.is_empty() {
            return Vec::new();
        }
        let request_pk = self.update_addr(rp.id, addr).await.unwrap_or_else(|err| {
            log::warn!("Peer registration failed: {err}");
            true
        });
        let mut reply = RendezvousMessage::new();
        reply.set_register_peer_response(RegisterPeerResponse {
            request_pk,
            ..Default::default()
        });
        let mut replies = vec![reply];
        if let Some(config) = self.config_update(rp.serial) {
            let mut update = RendezvousMessage::new();
            update.set_configure_update(config);
            replies.push(update);
        }
        replies
    }

    pub(super) async fn register_pk_reply(
        &mut self,
        rk: RegisterPk,
        addr: SocketAddr,
        ws: bool,
    ) -> RendezvousMessage {
        let result = self
            .handle_register_pk(rk, addr, ws)
            .await
            .unwrap_or_else(|err| {
                log::warn!("Public key registration failed: {err}");
                register_pk_response::Result::SERVER_ERROR
            });
        let mut reply = RendezvousMessage::new();
        reply.set_register_pk_response(RegisterPkResponse {
            result: result.into(),
            ..Default::default()
        });
        reply
    }

    pub(super) async fn handle_register_pk(
        &mut self,
        rk: RegisterPk,
        addr: SocketAddr,
        ws: bool,
    ) -> ResultType<register_pk_response::Result> {
        if rk.no_register_device {
            return Ok(register_pk_response::Result::NOT_DEPLOYED);
        }
        if crate::api_bridge::configured() {
            // ID-change requests omit pk. Use the registered identity, including retries after rename.
            let admission_pk = if !rk.old_id.is_empty() {
                let peer = match self.pm.get(&rk.old_id).await? {
                    Some(peer) => Some(peer),
                    None => self.pm.get(&rk.id).await?,
                };
                let Some(peer) = peer else {
                    return Ok(UUID_MISMATCH);
                };
                let peer = peer.read().await;
                if peer.uuid != rk.uuid {
                    return Ok(UUID_MISMATCH);
                }
                peer.pk.clone()
            } else {
                rk.pk.clone()
            };
            if !crate::api_bridge::admitted(&rk.id, &rk.uuid, &admission_pk, &addr.ip().to_string())
                .await?
            {
                return Ok(register_pk_response::Result::NOT_DEPLOYED);
            }
        }
        if !rk.old_id.is_empty() {
            if rk.uuid.is_empty() || !hbb_common::is_valid_custom_id(&rk.id) {
                return Ok(INVALID_ID_FORMAT);
            }
            return Ok(self.pm.change_id(&rk.old_id, &rk.id, &rk.uuid).await);
        }
        if rk.uuid.is_empty() || rk.pk.is_empty() {
            return Ok(INVALID_ID_FORMAT);
        }
        let id = rk.id;
        let ip = addr.ip().to_string();
        if id.len() < 6 {
            return Ok(UUID_MISMATCH);
        } else if !self.check_ip_blocker(&ip, &id).await {
            return Ok(TOO_FREQUENT);
        }
        let peer = self.pm.get_or(&id).await?;
        let (changed, ip_changed) = {
            let mut current = peer.write().await;
            if !current.matches_registration(&rk.uuid, &rk.pk, &ip) {
                return Ok(UUID_MISMATCH);
            }
            let (count, last) = &mut current.reg_pk;
            if last.elapsed().as_secs() > 6 {
                *count = 0;
            } else if *count > 2 {
                return Ok(TOO_FREQUENT);
            }
            *count += 1;
            *last = Instant::now();
            let ip_changed = !current.uuid.is_empty() && current.info.ip != ip;
            (
                current.uuid.is_empty() || current.pk != rk.pk || ip_changed,
                ip_changed,
            )
        };
        if ip_changed {
            let mut lock = IP_CHANGES.lock().await;
            if let Some((tm, ips)) = lock.get_mut(&id) {
                if tm.elapsed().as_secs() > IP_CHANGE_DUR {
                    *tm = Instant::now();
                    ips.clear();
                    ips.insert(ip.clone(), 1);
                } else if let Some(v) = ips.get_mut(&ip) {
                    *v += 1;
                } else {
                    ips.insert(ip.clone(), 1);
                }
            } else {
                lock.insert(
                    id.clone(),
                    (Instant::now(), HashMap::from([(ip.clone(), 1)])),
                );
            }
        }
        if changed || ws {
            return Ok(self.pm.update_pk(id, peer, addr, rk.uuid, rk.pk, ip).await);
        }
        Ok(register_pk_response::Result::OK)
    }

    pub(super) async fn update_addr(
        &mut self,
        id: String,
        socket_addr: SocketAddr,
    ) -> ResultType<bool> {
        if crate::api_bridge::configured() {
            if let Some(peer) = self.pm.get(&id).await? {
                let (uuid, pk) = {
                    let peer = peer.read().await;
                    (peer.uuid.clone(), peer.pk.clone())
                };
                if !crate::api_bridge::admitted(&id, &uuid, &pk, &socket_addr.ip().to_string())
                    .await?
                {
                    return Ok(true);
                }
            }
        }
        let (request_pk, ip_change) = self.pm.update_registration_addr(&id, socket_addr).await;
        if let Some(old) = ip_change {
            log::info!("IP change of {} from {} to {}", id, old, socket_addr);
        }
        Ok(request_pk)
    }

    async fn check_ip_blocker(&self, ip: &str, id: &str) -> bool {
        let mut lock = IP_BLOCKER.lock().await;
        let now = Instant::now();
        if let Some(old) = lock.get_mut(ip) {
            let counter = &mut old.0;
            if counter.1.elapsed().as_secs() > IP_BLOCK_DUR {
                counter.0 = 0;
            } else if counter.0 > 30 {
                return false;
            }
            counter.0 += 1;
            counter.1 = now;

            let counter = &mut old.1;
            let is_new = !counter.0.contains(id);
            if counter.1.elapsed().as_secs() > DAY_SECONDS {
                counter.0.clear();
            } else if counter.0.len() > 300 {
                return !is_new;
            }
            if is_new {
                counter.0.insert(id.to_owned());
            }
            counter.1 = now;
        } else {
            lock.insert(ip.to_owned(), ((0, now), (Default::default(), now)));
        }
        true
    }
}
