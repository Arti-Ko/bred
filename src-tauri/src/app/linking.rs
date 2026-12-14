use super::*;
use crate::domain::account::{LinkBundle, LinkTicket};
use anyhow::ensure;
impl App {
    pub fn account_id(&self) -> Id {
        self.store
            .account_of(self.me())
            .ok()
            .flatten()
            .unwrap_or_else(|| self.account.id())
    }
    pub async fn offer_link(&self) -> Result<String> {
        ensure!(
            self.store.get_setting("account.linked")?.is_none(),
            "Привязка доступна с основного устройства"
        );
        self.net.wait_reachable(LINK_WAIT).await;
        Ok(self.net.links.offer(self.net.addr_now()))
    }
    pub(super) async fn publish_device(&self, space: Id) -> Result<()> {
        let cert = self
            .store
            .devices_of(self.account_id())?
            .into_iter()
            .find(|c| c.device == self.me())
            .context("Нет удостоверения")?;
        self.commit_and_publish(space, EventKind::DeviceLink(cert))
            .await?;
        Ok(())
    }
    pub async fn approve_link(&self, device: Id, code: &str) -> Result<()> {
        ensure!(
            self.store.get_setting("account.linked")?.is_none()
                && device != self.me()
                && self.net.links.pending() == Some(device),
            "Проверьте код устройства"
        );
        let owner = self
            .account
            .own_cert(&self.store, self.me(), device_label())?;
        let cert = self
            .account
            .certify(device, "Связанное устройство", now_ms());
        let mut spaces = Vec::new();
        for space in self.ctx.space_list() {
            if self.store.is_removed(space.id, self.me())?
                || self.store.is_removed(space.id, device)?
            {
                continue;
            }
            let (epoch, event) = self.store.key_epoch(space.id)?;
            spaces.push((space, epoch, event));
        }
        let ids: Vec<_> = spaces.iter().map(|(s, _, _)| s.id).collect();
        self.net.links.approve(
            LinkBundle {
                owner,
                cert: cert.clone(),
                spaces,
                nick: self.nick(),
                avatar: load_avatar(&self.store)?,
            },
            code,
        )?;
        self.store.remember_device(&cert)?;
        for space in ids {
            if let Err(err) = self.publish_device(space).await {
                tracing::warn!(%err,"Не удалось опубликовать удостоверение");
            }
        }
        Ok(())
    }
    pub async fn accept_link(&self, text: &str) -> Result<()> {
        ensure!(
            text.len() < 16384
                && self.ctx.space_list().is_empty()
                && self.store.get_setting("account.linked")?.is_none(),
            "Нужно новое устройство без чатов и действующая ссылка"
        );
        let ticket = LinkTicket::decode(text)?;
        let bundle = self.net.receive_link(&ticket, self.me()).await?;
        self.net.links.cancel();
        self.store.import_link(&bundle)?;
        for (space, _, _) in &bundle.spaces {
            self.ctx.add_space(space.clone());
        }
        for (space, _, _) in bundle.spaces {
            if let Err(err) = self
                .net
                .join_via(space.clone(), std::slice::from_ref(&ticket.addr))
                .await
            {
                tracing::warn!(%err,"Повторное подключение при запуске");
            }
            if let Err(err) = self.announce_profile(space.id).await {
                tracing::warn!(%err,"Профиль сохранён локально, публикация не удалась");
            }
        }
        Ok(())
    }
    pub(super) fn existing_direct(&self, peer: Id) -> Result<Option<Id>> {
        let account = self.store.account_of(peer)?;
        ensure!(account != Some(self.account_id()), "Это ваше устройство");
        for space in self.ctx.space_list() {
            if let Some(other) = space.direct {
                if other == peer || (account.is_some() && self.store.account_of(other)? == account)
                {
                    return Ok(Some(space.id));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{sleep, timeout};
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_devices_exchange_history() {
        let root = std::env::temp_dir().join(format!("bred-link-{}", rand::random::<u64>()));
        let path = |name: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir.join("test.sqlite")
        };
        let (owner, _one) = App::start_with_key(&path("owner"), rand::random())
            .await
            .unwrap();
        let (guest, _two) = App::start_with_key(&path("guest"), rand::random())
            .await
            .unwrap();
        let space = owner.create_space("Проверка").await.unwrap();
        let channel = owner.channels(space).unwrap()[0].id;
        let original = owner
            .send_message(space, channel, "история", None, None, vec![])
            .await
            .unwrap();
        owner.net.wait_reachable(Duration::from_secs(5)).await;
        let link = owner.offer_link().await.unwrap();
        let pin = LinkTicket::decode(&link).unwrap().code(guest.me());
        let client = guest.clone();
        let receive = tokio::spawn(async move { client.accept_link(&link).await });
        timeout(Duration::from_secs(30), async {
            while owner.net.links.pending() != Some(guest.me()) {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("запрос на основном устройстве");
        assert!(owner.approve_link(guest.me(), "ошибка").await.is_err());
        owner.approve_link(guest.me(), &pin).await.unwrap();
        receive.await.unwrap().unwrap();
        assert_ne!(guest.me(), owner.me());
        assert_eq!(owner.account_id(), guest.account_id());
        assert!(guest.offer_link().await.is_err());
        assert!(owner.net.links.pending().is_none());
        timeout(Duration::from_secs(40), async {
            while guest.message(original).unwrap().is_none() {
                sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("история на втором устройстве");
        let reply = guest
            .send_message(space, channel, "ответ", None, None, vec![])
            .await
            .unwrap();
        timeout(Duration::from_secs(40), async {
            while owner.message(reply).unwrap().is_none() {
                sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("ответ на основном устройстве");
        owner.net.shutdown().await;
        guest.net.shutdown().await;
        drop((guest, owner));
        let _ = std::fs::remove_dir_all(root);
    }
}
