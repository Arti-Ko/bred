//! Одноразовая привязка. Ключ подписи аккаунта остаётся у владельца.
use super::{wire, Net};
use crate::domain::{
    account::{LinkBundle, LinkTicket, LINK_TTL_MS},
    now_ms, Id,
};
use anyhow::{anyhow, ensure, Result};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    EndpointAddr,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
    time::timeout,
};

pub const ALPN: &[u8] = b"bred/link/1";
struct Offer {
    ticket: LinkTicket,
    pending: Option<(Id, oneshot::Sender<LinkBundle>)>,
}
#[derive(Clone, Default)]
pub struct Links(Arc<parking_lot::Mutex<Option<Offer>>>);
impl std::fmt::Debug for Links {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Links")
    }
}
impl Links {
    pub fn offer(&self, addr: Vec<u8>) -> String {
        let ticket = LinkTicket {
            addr,
            secret: rand::random(),
            expires: now_ms() + LINK_TTL_MS,
        };
        let text = ticket.encode();
        *self.0.lock() = Some(Offer {
            ticket,
            pending: None,
        });
        text
    }
    pub fn cancel(&self) {
        self.0.lock().take();
    }
    pub fn pending(&self) -> Option<Id> {
        let mut guard = self.0.lock();
        if guard.as_ref()?.ticket.expired(now_ms()) {
            guard.take();
            return None;
        }
        guard
            .as_ref()?
            .pending
            .as_ref()
            .filter(|(_, tx)| !tx.is_closed())
            .map(|(id, _)| *id)
    }
    pub fn approve(&self, bundle: LinkBundle, code: &str) -> Result<()> {
        let mut guard = self.0.lock();
        let offer = guard
            .as_ref()
            .ok_or_else(|| anyhow!("Ссылка уже закрыта"))?;
        ensure!(!offer.ticket.expired(now_ms()), "Срок ссылки истёк");
        ensure!(
            offer.pending.as_ref().map(|p| p.0) == Some(bundle.cert.device),
            "Запрос изменился"
        );
        ensure!(
            code == offer.ticket.code(bundle.cert.device),
            "Неверный код устройства"
        );
        let (_, tx) = guard
            .take()
            .and_then(|o| o.pending)
            .ok_or_else(|| anyhow!("Нет запроса"))?;
        tx.send(bundle)
            .map_err(|_| anyhow!("Устройство отключилось"))
    }
    fn request(
        &self,
        id: Id,
        proof: [u8; 32],
    ) -> Result<([u8; 32], oneshot::Receiver<LinkBundle>)> {
        let mut guard = self.0.lock();
        let offer = guard.as_mut().ok_or_else(|| anyhow!("Нет ссылки"))?;
        ensure!(
            !offer.ticket.expired(now_ms()) && offer.ticket.proof(id) == proof,
            "Неверная ссылка"
        );
        ensure!(
            offer.pending.as_ref().is_none_or(|(_, tx)| tx.is_closed()),
            "Запрос уже ожидает"
        );
        let (tx, rx) = oneshot::channel();
        offer.pending = Some((id, tx));
        Ok((offer.ticket.channel_key(), rx))
    }
    async fn serve(&self, connection: Connection) -> Result<()> {
        let id = Id(*connection.remote_id().as_bytes());
        let (mut send, mut recv) =
            timeout(Duration::from_secs(8), connection.accept_bi()).await??;
        let mut proof = [0; 32];
        timeout(
            Duration::from_secs(8),
            AsyncReadExt::read_exact(&mut recv, &mut proof),
        )
        .await??;
        let (key, rx) = self.request(id, proof)?;
        let bundle = tokio::select! {
            result=timeout(Duration::from_secs(120),rx)=> result??,
            _=connection.closed()=>return Ok(()),
        };
        let raw = wire::seal(&key, &bundle)?;
        ensure!(raw.len() <= wire::MAX_FRAME, "Слишком много пространств");
        wire::write_frame(&mut send, &raw).await?;
        send.shutdown().await?;
        // Дождаться доставки последних байтов даже на медленном ретрансляторе.
        // Получатель сам закроет соединение после проверки пакета.
        let _ = timeout(Duration::from_secs(20), connection.closed()).await;
        Ok(())
    }
}
impl ProtocolHandler for Links {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _ = timeout(Duration::from_secs(150), self.serve(connection)).await;
        Ok(())
    }
}
impl Net {
    pub async fn receive_link(&self, ticket: &LinkTicket, me: Id) -> Result<LinkBundle> {
        ensure!(!ticket.expired(now_ms()), "Ссылка устарела");
        let addr: EndpointAddr = postcard::from_bytes(&ticket.addr)?;
        let owner = Id(*addr.id.as_bytes());
        ensure!(owner != me, "Откройте ссылку на другом устройстве");
        // Ретранслятор может потерять маршрут уже после QUIC-рукопожатия.
        // Повторяем только транспортные сбои, пока действует одноразовая ссылка.
        let mut attempts = 0;
        let raw = loop {
            ensure!(!ticket.expired(now_ms()), "Ссылка устарела");
            attempts += 1;
            let attempt = async {
                let c = timeout(
                    Duration::from_secs(25),
                    self.endpoint.connect(addr.clone(), ALPN),
                )
                .await??;
                let (mut send, mut recv) = c.open_bi().await?;
                AsyncWriteExt::write_all(&mut send, &ticket.proof(me)).await?;
                send.shutdown().await?;
                wire::read_frame(&mut recv).await
            };
            match timeout(Duration::from_secs(150), attempt).await {
                Ok(Ok(raw)) => break raw,
                Ok(Err(err)) if attempts < 3 && (err.is::<std::io::Error>() || err.is::<iroh::endpoint::ConnectionError>() || err.is::<tokio::time::error::Elapsed>() || err.is::<iroh::endpoint::ConnectError>()) => {
                    tracing::warn!(attempts, "Повтор подключения к основному устройству");
                    tokio::time::sleep(Duration::from_secs(attempts)).await;
                }
                _ => anyhow::bail!("Связь прервалась. Создайте новую ссылку на основном устройстве и повторите привязку"),
            }
        };
        let bundle: LinkBundle = wire::open(&ticket.channel_key(), &raw)?;
        ensure!(
            bundle.owner.device == owner
                && bundle.cert.device == me
                && bundle.owner.account == bundle.cert.account
                && crate::identity::verify_cert(&bundle.owner)
                && crate::identity::verify_cert(&bundle.cert),
            "Неверные удостоверения"
        );
        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_is_bound_to_guest_and_cancellation_drops_request() {
        let links = Links::default();
        let t = LinkTicket::decode(&links.offer(vec![1])).unwrap();
        let guest = Id([2; 32]);
        assert!(links.request(guest, t.proof(Id([3; 32]))).is_err());
        let (_, mut rx) = links.request(guest, t.proof(guest)).unwrap();
        assert_eq!(links.pending(), Some(guest));
        assert!(links.request(guest, t.proof(guest)).is_err());
        links.cancel();
        assert!(matches!(
            rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(links.request(guest, t.proof(guest)).is_err());
    }
}
