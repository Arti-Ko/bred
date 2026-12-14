//! Прикладной слой: собирает хранилище, личность и сеть в одно целое
//! и предоставляет операции, которыми пользуется UI.

mod governance;
mod linking;

pub use governance::{GovernanceView, InviteOptions, InviteView, PrivacyView};

use anyhow::{anyhow, Context, Result};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{
    audio::AudioEngine,
    domain::{now_ms, Attachment, Clock, EventKind, Hello, Id, SignedEvent, SpaceId},
    identity::{device_label, load_avatar, load_nick, save_avatar, save_nick, Account, Identity},
    net::{
        ctx::Notice,
        wire::{PlayerCommand, PlayerState},
        Ctx, Net,
    },
    player,
    store::{ChannelRow, MemberRow, MessageRow, SpaceRow, Store},
};

/// Сколько сообщений отдаём в ленту за раз.
pub const PAGE: usize = 200;
/// Сколько ждём пригодного для интернета адреса, прежде чем отдать ссылку.
const LINK_WAIT: Duration = Duration::from_secs(10);

/// Потолок на файл, который можно показать прямо в ленте. Равен порогу, до
/// которого интерфейс сам тянет картинки (`AUTO_FETCH_LIMIT`): было 16 МБ при
/// 64 в интерфейсе, и фото от 16 до 64 МБ скачивались, но показывались битыми.
const PREVIEW_LIMIT: u64 = 64 * 1024 * 1024;

/// Как часто ведущий подтверждает состояние общего плеера.
///
/// Чаще присутствия: по этому же сообщению едет «играет / на паузе», а его
/// человек меняет кнопкой и ждёт, что у соседей отзовётся сразу, а не через
/// десять секунд.
const PLAYER_BEAT: Duration = Duration::from_secs(2);

/// Сколько блоков захваченной музыки ждут кодировщика.
///
/// Очередь короткая намеренно: музыка идёт в реальном времени, и блок, который
/// не успел уехать за полсекунды, слушателю уже не нужен — а неограниченная
/// очередь при задумавшемся кодировщике съедает память.
pub const MUSIC_QUEUE: usize = 32;

/// Свой зов в комнату — чтобы дать ему отбой.
struct OwnRing {
    space: SpaceId,
    channel: Id,
    id: u64,
    /// Кому зов ушёл — отбой нужен ровно им.
    targets: Vec<Id>,
}

/// Форма отчёта о проблеме: что о ней знает ядро.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReportInfo {
    /// Зашит ли в эту сборку ключ бота.
    pub configured: bool,
    /// Номер человека, вида `4829-1305`, — по нему ищутся его отчёты.
    pub number: String,
    pub kinds: Vec<crate::report::format::Kind>,
}

/// Аккаунт для интерфейса: кто я и какие у меня устройства.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AccountInfo {
    pub account: Id,
    /// Это устройство.
    pub device: Id,
    pub devices: Vec<DeviceRow>,
    pub primary: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceRow {
    pub device: Id,
    pub name: String,
    pub issued: i64,
}

/// Живая трансляция звука приложения.
struct Music {
    /// Пока эта запись жива, жив и захват: остановка — в `Drop` у `Tap`.
    tap: player::Tap,
    source: String,
    space: SpaceId,
    channel: Id,
}

pub struct App {
    pub store: Arc<Store>,
    pub ctx: Arc<Ctx>,
    pub net: Arc<Net>,
    /// Что мы сами сейчас транслируем. Пусто — ведущий не мы.
    music: parking_lot::Mutex<Option<Music>>,
    /// Идёт ли уже цикл подтверждений. Иначе перезапуск трансляции оставлял бы
    /// второй такой цикл, и состояние уходило бы в рой дважды за такт.
    music_beating: std::sync::atomic::AtomicBool,
    /// Звук звонка: кодирование, приём с восстановлением потерь, сведение.
    pub audio: AudioEngine,
    /// Микрофон и колонки ядра — мимо окна (`audio::device`).
    pub native_audio: crate::audio::device::NativeAudio,
    /// Последний свой зов в комнату — чтобы дать отбой, выходя из неё.
    ring: parking_lot::Mutex<Option<OwnRing>>,
    /// Аккаунт, к которому привязано это устройство. См. `domain::account`.
    pub account: Account,
    /// Отчёты о проблемах — в Telegram разработчика.
    reporter: crate::report::Reporter,
    /// Канал «Обновления БРЕД» — посты из релизов GitHub.
    pub news: Arc<crate::news::News>,
    /// Сейф с ключом базы — чтобы поставить или снять код-пароль.
    vault: crate::vault::Vault,
    db_key: parking_lot::Mutex<[u8; 32]>,
}

impl App {
    /// Полная инициализация без кода: ключ базы — из сейфа устройства.
    pub async fn start(db_path: &Path) -> Result<(Arc<Self>, UnboundedReceiver<Notice>)> {
        let vault = crate::vault::Vault::at(data_dir_of(db_path));
        let key = vault.open_key()?;
        Self::start_with_key(db_path, key).await
    }

    /// Полная инициализация известным ключом базы — после ввода кода.
    /// Возвращает приложение и поток уведомлений для UI.
    pub async fn start_with_key(
        db_path: &Path,
        db_key: [u8; 32],
    ) -> Result<(Arc<Self>, UnboundedReceiver<Notice>)> {
        Self::start_with_keys(db_path, db_key, None).await
    }

    /// То же, но с запасным ключом: смена кода могла оборваться посреди
    /// перешифровки, и база осталась на прежнем. Тогда открываем прежним и
    /// доводим переход до конца.
    pub async fn start_with_keys(
        db_path: &Path,
        db_key: [u8; 32],
        previous: Option<[u8; 32]>,
    ) -> Result<(Arc<Self>, UnboundedReceiver<Notice>)> {
        let vault = crate::vault::Vault::at(data_dir_of(db_path));
        let store = match (Store::open(db_path, &db_key), previous) {
            (Ok(store), _) => store,
            (Err(err), None) => return Err(err),
            (Err(err), Some(old)) => {
                let store = Store::open(db_path, &old).map_err(|_| err)?;
                store.rekey(&db_key)?;
                tracing::info!("перешифровка базы на новый ключ доведена до конца");
                store
            }
        };
        let store = Arc::new(store);
        let identity = Identity::load_or_create(&store)?;
        store.set_me(identity.id());
        // Аккаунт заводится при первом запуске версии, где он появился: у
        // прежних пользователей их единственное устройство становится первым
        // устройством аккаунта, и ничего из привычного не меняется.
        let account = Account::load_or_create(&store)?;
        let cert = if let Some(raw) = store.get_setting("account.linked")? {
            let cert: crate::domain::account::DeviceCert = postcard::from_bytes(&raw)?;
            anyhow::ensure!(
                cert.device == identity.id() && crate::identity::verify_cert(&cert),
                "Неверное удостоверение устройства"
            );
            cert
        } else {
            account.own_cert(&store, identity.id(), device_label())?
        };
        store.remember_device(&cert)?;

        let spaces = store.spaces()?;
        let clock = Clock::new(store.max_lamport()?);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

        // Вложения кладём рядом с базой: один каталог данных на всё приложение.
        let blob_dir = db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("blobs");
        let audio = AudioEngine::new(tx.clone());
        let news = crate::news::News::new(store.clone(), tx.clone());
        let ctx = Arc::new(Ctx::new(
            store.clone(),
            identity,
            spaces,
            clock,
            tx,
            &blob_dir,
        ));
        let net = Net::spawn(ctx.clone()).await?;

        // Звук идёт мимо вебвью: из сети прямо в джиттер-буферы движка, а
        // закодированное движком — прямо в сеть. Ссылка на сеть слабая: иначе
        // сеть и движок держали бы друг друга вечно.
        let inbound = audio.clone();
        net.media()
            .set_audio(Arc::new(move |packet| inbound.push(packet)));
        let media = Arc::downgrade(net.media());
        audio.set_send(Arc::new(move |track, codec, ts, data: &[u8]| {
            if let Some(media) = media.upgrade() {
                if let Err(err) = media.broadcast(track, true, codec, ts, data) {
                    tracing::trace!(%err, "звуковой кадр не ушёл");
                }
            }
        }));
        tracing::info!(
            me = %ctx.identity.id().short(),
            endpoint = %net.endpoint_id(),
            spaces = ctx.space_list().len(),
            "БРЕД запущен"
        );

        Ok((
            Arc::new(Self {
                store,
                ctx,
                net,
                music: parking_lot::Mutex::new(None),
                music_beating: std::sync::atomic::AtomicBool::new(false),
                audio,
                native_audio: Default::default(),
                ring: parking_lot::Mutex::new(None),
                account,
                reporter: crate::report::Reporter::new(),
                news,
                vault,
                db_key: parking_lot::Mutex::new(db_key),
            }),
            rx,
        ))
    }

    /// Публичная половина ключа согласования — её видят собеседники.
    pub fn dh_public(&self) -> Id {
        crate::identity::dh_public(self.ctx.identity.dh())
    }

    /// Личная визитка: ссылка, по которой с тобой можно связаться напрямую,
    /// не имея ни одного общего пространства.
    pub async fn personal_link(&self) -> String {
        // Пара секунд ожидания против ссылки, по которой невозможно прийти:
        // сразу после запуска у нас только адреса домашней сети.
        self.net.wait_reachable(LINK_WAIT).await;
        Hello {
            id: self.me(),
            nick: self.nick(),
            dh: self.dh_public(),
            addr: self.net.addr_now(),
        }
        .encode()
    }

    /// Открыть личную переписку по чужой визитке.
    pub async fn open_direct_link(&self, link: &str) -> Result<SpaceId> {
        let hello = Hello::decode(link)?;
        if hello.id == self.me() {
            return Err(anyhow!("это ваша собственная ссылка"));
        }

        if let Some(existing) = self.existing_direct(hello.id)? {
            return Ok(existing);
        }
        let shared = crate::identity::shared_secret(self.ctx.identity.dh(), hello.dh);
        let mut space = crate::domain::direct_space(self.me(), hello.id, shared);
        space.name = hello.nick.clone();

        if self.ctx.space(space.id).is_none() {
            self.store.save_space(&space)?;
            self.ctx.add_space(space.clone());
        }
        // Запоминаем собеседника, иначе после перезапуска мы не сможем
        // ни назвать его, ни завести переписку заново.
        self.store
            .remember_peer(space.id, hello.id, &hello.nick, hello.dh)?;

        let bootstrap = if hello.addr.is_empty() {
            Vec::new()
        } else {
            vec![hello.addr]
        };
        self.net.join_via(space.clone(), &bootstrap).await?;

        if self.store.channels(space.id)?.is_empty() {
            self.create_channel(space.id, "личное", "личное", false)
                .await?;
        }
        self.announce_profile(space.id).await?;
        Ok(space.id)
    }

    /// Завести или открыть личную переписку. Приглашение не нужно: адрес и ключ
    /// обе стороны выводят из своих ключей и ключа собеседника.
    pub async fn open_direct(&self, peer: Id) -> Result<SpaceId> {
        if peer == self.me() {
            return Err(anyhow!("нельзя писать самому себе"));
        }
        let peer_dh = self
            .store
            .peer_dh(peer)?
            .ok_or_else(|| anyhow!("у собеседника ещё нет ключа для личной переписки"))?;

        if let Some(existing) = self.existing_direct(peer)? {
            return Ok(existing);
        }
        let shared = crate::identity::shared_secret(self.ctx.identity.dh(), peer_dh);
        let mut space = crate::domain::direct_space(self.me(), peer, shared);
        space.name = self.store.peer_nick(peer)?.unwrap_or_else(|| peer.short());

        if self.ctx.space(space.id).is_some() {
            return Ok(space.id);
        }
        self.store.save_space(&space)?;
        self.ctx.add_space(space.clone());
        self.net.join(space.clone()).await?;

        // Канал в личной переписке ровно один, и завести его должны обе стороны
        // одинаково — иначе у каждого будет свой. Имя фиксировано, а слияние
        // двух одинаковых каналов делает обычная сходимость лога.
        if self.store.channels(space.id)?.is_empty() {
            self.create_channel(space.id, "личное", "личное", false)
                .await?;
        }
        self.announce_profile(space.id).await?;
        Ok(space.id)
    }

    // ── свои эмодзи и стикеры ───────────────────────────────────────────────

    /// Добавить свой эмодзи или стикер: картинка уезжает как вложение,
    /// имя становится доступным как `:имя:`.
    pub async fn add_emoji(
        &self,
        space: SpaceId,
        name: &str,
        path: &Path,
        sticker: bool,
    ) -> Result<()> {
        let name = name.trim().trim_matches(':').to_string();
        if name.is_empty() || name.chars().count() > 32 {
            return Err(anyhow!("имя эмодзи должно быть от 1 до 32 символов"));
        }
        if !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        {
            return Err(anyhow!(
                "в имени можно только буквы, цифры, дефис и подчёркивание"
            ));
        }

        let attachment = self.attach(path).await?;
        if !attachment.mime.starts_with("image/") {
            return Err(anyhow!("эмодзи может быть только картинкой"));
        }
        self.commit_and_publish(
            space,
            EventKind::EmojiAdd {
                name,
                hash: attachment.hash,
                sticker,
            },
        )
        .await?;
        Ok(())
    }

    pub async fn remove_emoji(&self, space: SpaceId, name: &str) -> Result<()> {
        self.commit_and_publish(
            space,
            EventKind::EmojiRemove {
                name: name.trim().trim_matches(':').to_string(),
            },
        )
        .await?;
        Ok(())
    }

    pub fn emojis(&self, space: SpaceId) -> Result<Vec<crate::store::EmojiRow>> {
        self.store.emojis(space)
    }

    pub fn me(&self) -> Id {
        self.ctx.identity.id()
    }

    /// Что показать в форме отчёта: настроена ли отправка, номер человека и
    /// виды проблем.
    pub fn report_info(&self) -> ReportInfo {
        ReportInfo {
            configured: crate::report::configured(),
            number: crate::report::format::user_number(self.account_id()),
            kinds: crate::report::format::KINDS.to_vec(),
        }
    }

    /// Отправить отчёт о проблеме. Возвращает его номер.
    pub async fn send_report(
        &self,
        draft: crate::report::Draft,
        sent_at: String,
    ) -> Result<String> {
        let context = crate::report::Context {
            nick: self.nick(),
            account: self.account_id(),
            device: self.me(),
            network: self.network_line(),
            log: draft.with_log.then(crate::logs::snapshot),
            sent_at,
        };
        self.reporter.send(draft, context).await
    }

    /// Состояние сети одной строкой — для отчётов.
    fn network_line(&self) -> String {
        {
            let relay = self.net.relay_now();
            let neighbors = self.net.neighbor_count();
            let call = self
                .net
                .media()
                .active()
                .map(|_| {
                    format!(
                        " · в звонке, на связи {} из {}",
                        self.net.media().connected().len(),
                        self.net.media().participants().len().saturating_sub(1)
                    )
                })
                .unwrap_or_default();
            match relay {
                Some(url) => format!("соседей {neighbors} · ретранслятор {url}{call}"),
                None => format!("соседей {neighbors} · ретранслятора нет{call}"),
            }
        }
    }

    /// Журнал после звонка — в Telegram и на почту, у всех участников.
    ///
    /// Звонок, где так никто и не подключился, не шлём: изучать там нечего.
    /// Ждём пару секунд после выхода, чтобы в журнал попало, как рвались
    /// соединения, — это и есть самое интересное.
    fn report_call(self: &Arc<Self>, trace: crate::net::media::CallTrace) {
        let app = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            app.send_call_report(trace).await;
        });
    }

    /// Идёт ли сейчас звонок.
    pub fn net_media_active(&self) -> bool {
        self.net.media().active().is_some()
    }

    /// Закрывают БРЕД посреди звонка: выйти из него и успеть отправить журнал.
    /// Возвращает `false`, если звонка не было и ждать нечего.
    pub async fn finish_call_on_exit(self: &Arc<Self>) -> bool {
        let Some(trace) = self.net.media().trace() else {
            return false;
        };
        self.net.media().leave();
        self.native_audio.stop();
        let space = trace.space;
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.net.announce_presence(space),
        )
        .await;
        let sent = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            self.send_call_report(trace),
        )
        .await;
        if sent.is_err() {
            tracing::warn!("журнал звонка не успел уйти до закрытия");
        }
        true
    }

    async fn send_call_report(self: &Arc<Self>, trace: crate::net::media::CallTrace) {
        if trace.peers.is_empty() {
            return;
        }
        let app = self.clone();
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let space = app
                .ctx
                .space(trace.space)
                .map(|s| s.name)
                .unwrap_or_else(|| trace.space.short());
            let channel = app
                .store
                .channels(trace.space)
                .ok()
                .and_then(|rows| rows.into_iter().find(|r| r.id == trace.channel))
                .map(|r| r.name)
                .unwrap_or_else(|| trace.channel.short());
            let participants = trace
                .peers
                .iter()
                .map(|id| load_nick(&app.store, *id).unwrap_or_else(|_| id.short()))
                .collect();
            let links = trace
                .links
                .mine
                .iter()
                .map(|l| {
                    let who = load_nick(&app.store, l.peer).unwrap_or_else(|_| l.peer.short());
                    let path = if l.relay {
                        "ретранслятор"
                    } else {
                        "напрямую"
                    };
                    format!("{who}: {path}, {} мс, потери {}%", l.rtt_ms, l.loss)
                })
                .collect::<Vec<_>>()
                .join("; ");
            let summary = crate::report::CallSummary {
                thread: crate::report::format::call_thread(&trace.channel.short(), now),
                space,
                channel,
                participants,
                minutes: trace.length.as_secs().div_ceil(60),
                links: if links.is_empty() {
                    "замеров нет".into()
                } else {
                    links
                },
            };
            let context = crate::report::Context {
                nick: app.nick(),
                account: app.account_id(),
                device: app.me(),
                network: app.network_line(),
                log: Some(crate::logs::snapshot()),
                sent_at: crate::report::format::utc_stamp(now),
            };
            if let Err(err) = app.reporter.send_call(summary, context).await {
                tracing::warn!(%err, "журнал звонка не ушёл");
            }
        }
    }

    /// Аккаунт и его устройства — для экрана «мои устройства».
    pub fn account_info(&self) -> Result<AccountInfo> {
        Ok(AccountInfo {
            primary: self.account_id() == self.account.id(),
            account: self.account_id(),
            device: self.me(),
            devices: self
                .store
                .devices_of(self.account_id())?
                .into_iter()
                .map(|cert| DeviceRow {
                    device: cert.device,
                    name: cert.name,
                    issued: cert.issued,
                })
                .collect(),
        })
    }

    pub fn nick(&self) -> String {
        load_nick(&self.store, self.me()).unwrap_or_else(|_| self.me().short())
    }

    // ── пространства ────────────────────────────────────────────────────────

    /// Создаёт новое пространство. Ключ генерируется здесь и дальше живёт
    /// только у тех, кому дали ссылку-приглашение.
    /// Выйти из пространства и стереть его историю с этого устройства.
    pub async fn leave_space(&self, space: SpaceId) -> Result<()> {
        if self.ctx.space(space).is_none() {
            return Err(anyhow!("пространство не найдено"));
        }
        self.net.leave(space);
        self.store.forget_space(space)?;
        Ok(())
    }

    pub fn spaces(&self) -> Result<Vec<SpaceRow>> {
        self.store.space_rows()
    }

    // ── каналы и сообщения ──────────────────────────────────────────────────

    pub async fn create_channel(
        &self,
        space: SpaceId,
        name: &str,
        category: &str,
        voice: bool,
    ) -> Result<Id> {
        let name = validate_name(name, "название канала")?;
        let signed = self
            .commit_and_publish(
                space,
                EventKind::ChannelCreate {
                    name,
                    category: category.trim().to_string(),
                    voice,
                },
            )
            .await?;
        Ok(signed.id())
    }

    pub fn channels(&self, space: SpaceId) -> Result<Vec<ChannelRow>> {
        self.store.channels(space)
    }

    pub fn messages(&self, channel: Id, before: Option<u64>) -> Result<Vec<MessageRow>> {
        self.store.messages(channel, PAGE, before)
    }

    pub fn thread(&self, root: Id) -> Result<Vec<MessageRow>> {
        self.store.thread(root)
    }

    /// Байты и тип вложения для схемы `bredfile://`. Синхронно: обработчик
    /// схемы вызывается вне асинхронного контекста.
    pub fn attachment_file(&self, hash: Id) -> Option<(Vec<u8>, String)> {
        let path = self.store.blob_path(hash).ok()??;
        if !path.exists() || std::fs::metadata(&path).ok()?.len() > PREVIEW_LIMIT {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let stored = self
            .store
            .attachment(hash)
            .ok()
            .flatten()
            .map(|a| a.mime)
            .unwrap_or_default();

        // У эмодзи и аватаров в логе записано `image/*` — это не настоящий тип,
        // и браузер такую картинку не рисует. Определяем по содержимому.
        let mime = if stored.contains('*') || stored.is_empty() {
            sniff_mime(&bytes).to_string()
        } else {
            stored
        };
        Some((bytes, mime))
    }

    /// Адрес вложения для интерфейса. Схема на Windows и на остальных системах
    /// выглядит по-разному, поэтому собираем её здесь, а не в интерфейсе.
    pub fn attachment_url(&self, hash: Id) -> String {
        if cfg!(any(windows, target_os = "android")) {
            format!("http://bredfile.localhost/{hash}")
        } else {
            format!("bredfile://localhost/{hash}")
        }
    }

    /// Скопировать вложение туда, куда указал пользователь.
    ///
    /// Хранилище вложений — служебный каталог внутри данных приложения; человеку
    /// нужен файл у себя, а не путь в недрах Library.
    pub async fn save_attachment(&self, hash: Id, target: &Path) -> Result<()> {
        let source = self
            .store
            .blob_path(hash)?
            .filter(|p| p.exists())
            .ok_or_else(|| anyhow!("файл ещё не скачан"))?;
        tokio::fs::copy(&source, target)
            .await
            .with_context(|| format!("не удалось сохранить в {}", target.display()))?;
        Ok(())
    }

    /// Убрать с диска файлы, на которые больше нет ни одной ссылки.
    /// Возвращает, сколько байт освободилось.
    pub async fn collect_garbage(&self) -> Result<u64> {
        let mut freed = 0;
        for (hash, path) in self.store.orphan_blobs()? {
            let size = tokio::fs::metadata(&path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            if tokio::fs::remove_file(&path).await.is_ok() || !path.exists() {
                self.store.forget_blob(hash)?;
                freed += size;
            }
        }
        if freed > 0 {
            tracing::info!(freed, "убрали неиспользуемые вложения");
        }
        Ok(freed)
    }

    pub fn message(&self, id: Id) -> Result<Option<MessageRow>> {
        self.store.message(id)
    }

    pub async fn send_message(
        &self,
        space: SpaceId,
        channel: Id,
        body: &str,
        reply_to: Option<Id>,
        thread: Option<Id>,
        attachments: Vec<Attachment>,
    ) -> Result<Id> {
        let body = body.trim();
        if body.is_empty() && attachments.is_empty() {
            return Err(anyhow!("пустое сообщение"));
        }
        if body.chars().count() > 2000 {
            return Err(anyhow!("сообщение длиннее 2000 символов"));
        }

        let signed = self
            .commit_and_publish(
                space,
                EventKind::Message {
                    channel,
                    body: body.to_string(),
                    reply_to,
                    thread,
                    attachments,
                },
            )
            .await?;
        Ok(signed.id())
    }

    pub async fn react(&self, space: SpaceId, target: Id, emoji: &str, remove: bool) -> Result<()> {
        let emoji = emoji.trim();
        // Ограничение в восемь символов отсекало собственные эмодзи вида
        // `:паррот:` — реакцией своей картинкой пользоваться было нельзя.
        if emoji.is_empty() || emoji.chars().count() > 40 {
            return Err(anyhow!("некорректная реакция"));
        }
        self.commit_and_publish(
            space,
            EventKind::Reaction {
                target,
                emoji: emoji.to_string(),
                remove,
            },
        )
        .await?;
        Ok(())
    }

    pub async fn edit_message(&self, space: SpaceId, target: Id, body: &str) -> Result<()> {
        let body = body.trim();
        if body.is_empty() {
            return Err(anyhow!("пустое сообщение"));
        }
        self.commit_and_publish(
            space,
            EventKind::Edit {
                target,
                body: body.to_string(),
            },
        )
        .await?;
        Ok(())
    }

    pub async fn delete_message(&self, space: SpaceId, target: Id) -> Result<()> {
        self.commit_and_publish(space, EventKind::Delete { target })
            .await?;
        Ok(())
    }

    // ── звонки ──────────────────────────────────────────────────────────────

    /// Войти в звонок. Комната — это голосовой канал: достаточно объявить
    /// присутствие в нём, остальное сделает сетка соединений.
    pub async fn join_call(self: &Arc<Self>, space: SpaceId, channel: Id) -> Result<()> {
        if self.ctx.space(space).is_none() {
            return Err(anyhow!("пространство не найдено"));
        }
        // Ушли из прошлой комнаты прямо в новую — её журнал тоже нужен.
        if let Some(trace) = self.net.media().trace().filter(|t| t.channel != channel) {
            self.report_call(trace);
        }
        self.net.media().join(space, channel);
        self.net.announce_presence(space).await
    }

    pub async fn leave_call(self: &Arc<Self>) -> Result<()> {
        let active = self.net.media().active();
        // Ушли — звать в комнату больше некуда. Отбой, иначе у позванных
        // ещё полминуты звонил бы звонок в пустую комнату.
        self.cancel_ring();
        let trace = self.net.media().trace();
        self.net.media().leave();
        if let Some(trace) = trace {
            self.report_call(trace);
        }
        self.native_audio.stop();
        self.audio.stop();
        if let Some((space, _)) = active {
            self.net.announce_presence(space).await?;
        }
        Ok(())
    }

    /// Позвать людей в свою комнату. Пустой список — всех в пространстве.
    ///
    /// Зов идёт каждому прямым соединением (`net::ring`), параллельно.
    /// Возвращает, скольким он действительно доставлен: до тех, кого нет в
    /// сети, он не дойдёт — сервера, который придержал бы его, у нас нет.
    pub async fn ring(self: &Arc<Self>, to: Vec<Id>) -> Result<usize> {
        let Some((space, channel)) = self.net.media().active() else {
            return Err(anyhow!("сначала надо войти в комнату"));
        };
        let me = self.me();
        let inside: std::collections::HashSet<Id> =
            self.net.media().participants().into_iter().collect();
        let targets: Vec<Id> = self
            .ctx
            .presence_of(space)
            .into_iter()
            .map(|p| p.author)
            .filter(|author| *author != me && !inside.contains(author))
            .filter(|author| to.is_empty() || to.contains(author))
            .collect();

        // Прежний зов гасим: иначе у позванных первым он звенел бы до своего
        // таймаута, хотя звонящий уже зовёт заново.
        self.cancel_ring();

        let id = rand::Rng::random::<u64>(&mut rand::rng());
        *self.ring.lock() = Some(OwnRing {
            space,
            channel,
            id,
            targets: targets.clone(),
        });
        let frame = crate::net::ring::RingFrame {
            space,
            id,
            channel,
            cancel: false,
        };
        let mut sends = tokio::task::JoinSet::new();
        for target in targets {
            let net = self.net.clone();
            let frame = frame.clone();
            sends.spawn(async move { net.send_ring(target, &frame).await });
        }
        let mut delivered = 0;
        while let Some(done) = sends.join_next().await {
            match done {
                Ok(Ok(())) => delivered += 1,
                Ok(Err(err)) => tracing::debug!(%err, "зов не доставлен"),
                Err(err) => tracing::debug!(%err, "доставка зова оборвалась"),
            }
        }
        Ok(delivered)
    }

    /// Дать отбой своему последнему зову. Не ждёт доставки: выход из комнаты
    /// не должен висеть на чужой сети.
    fn cancel_ring(self: &Arc<Self>) {
        let Some(own) = self.ring.lock().take() else {
            return;
        };
        let frame = crate::net::ring::RingFrame {
            space: own.space,
            id: own.id,
            channel: own.channel,
            cancel: true,
        };
        for target in own.targets {
            let net = self.net.clone();
            let frame = frame.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = net.send_ring(target, &frame).await {
                    tracing::debug!(%err, "отбой не доставлен");
                }
            });
        }
    }

    pub fn call_state(&self) -> Option<(SpaceId, Id)> {
        self.net.media().active()
    }

    pub fn call_participants(&self) -> Vec<Id> {
        self.net.media().participants()
    }

    /// Кадр из интерфейса — в сеть. Синхронно: путь кадра должен быть коротким.
    pub fn send_media(&self, raw: &[u8]) -> Result<()> {
        let (track, keyframe, codec, ts, data) = crate::net::media::decode_from_ui(raw)?;
        self.net.media().broadcast(track, keyframe, codec, ts, data)
    }

    /// Отсчёты своего звука из вебвью — в кодировщик ядра.
    ///
    /// Формат: `[0]` дорожка, дальше int16 LE. Не в звонке — молча выбрасываем:
    /// захват мог прислать последний блок уже после выхода.
    pub fn send_pcm(&self, raw: &[u8]) -> Result<()> {
        if self.net.media().active().is_none() {
            return Ok(());
        }
        let Some((&code, body)) = raw.split_first() else {
            return Err(anyhow!("пустой блок звука"));
        };
        let track = crate::net::Track::from_code(code)
            .filter(|track| track.is_audio())
            .ok_or_else(|| anyhow!("неизвестная звуковая дорожка {code}"))?;
        let samples: Vec<f32> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0)
            .collect();
        self.audio.send_pcm(track, &samples)
    }

    // ── общий плеер ─────────────────────────────────────────────────────────

    /// Что можно подключить: приложения плюс весь звук системы.
    pub fn music_sources(&self) -> Result<Vec<player::Source>> {
        player::sources()
    }

    /// Начать транслировать звук приложения на всю комнату.
    pub fn music_start(self: &Arc<Self>, source: &str) -> Result<()> {
        let Some((space, channel)) = self.net.media().active() else {
            return Err(anyhow!("сначала надо войти в звонок"));
        };
        // Ведущий один на пространство. Двое сразу — это две музыки поверх
        // друг друга, и никто не поймёт, чью паузу он нажимает.
        if let Some(state) = self.ctx.player_of(space) {
            if state.host != self.ctx.identity.id() {
                let who = self.ctx.nick_of(space, state.host);
                return Err(anyhow!(
                    "в пространстве уже транслирует {who} — сначала пусть выключит"
                ));
            }
        }
        // Свой прежний захват отпускаем до нового: два потока с одного
        // источника система не даст, да он и не нужен.
        self.music.lock().take();

        let name = self
            .music_sources()
            .unwrap_or_default()
            .into_iter()
            .find(|candidate| candidate.id == source)
            .map(|candidate| candidate.name)
            .unwrap_or_else(|| source.to_string());

        // Кодирует тот же движок, что и голос, — но не в потоке захвата: тот
        // зовёт нас из аудиорендера системы, и ждать там нельзя ни
        // миллисекунды. Блоки уезжают в очередь, кодировщик разбирает её сам.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<f32>>(MUSIC_QUEUE);
        let audio = self.audio.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(block) = rx.recv().await {
                if let Err(err) = audio.send_pcm(crate::net::Track::Music, &block) {
                    tracing::debug!(%err, "блок музыки не закодирован");
                }
            }
        });
        let sink: player::Sink = Arc::new(move |samples: &[f32]| {
            let _ = tx.try_send(samples.to_vec());
        });

        let tap = player::Tap::start(source, sink)?;
        *self.music.lock() = Some(Music {
            tap,
            source: name,
            space,
            channel,
        });
        self.clone().beat_player();
        Ok(())
    }

    /// Выключить свою трансляцию.
    pub async fn music_stop(&self) {
        let Some(music) = self.music.lock().take() else {
            return;
        };
        // Себе — напрямую: рой не возвращает отправителю его же сообщения,
        // и через него ведущий о себе не узнаёт ничего.
        self.ctx.note_player(music.space, None);
        // Остальным — вслух, а не дать протухнуть: иначе у слушателей ещё шесть
        // секунд висит панель с кнопками, которые уже никуда не ведут.
        let _ = self.net.publish_player(music.space, None).await;
    }

    /// Что играет в пространстве — для интерфейса.
    pub fn player_state(&self, space: SpaceId) -> Option<PlayerState> {
        self.ctx.player_of(space)
    }

    /// Нажать кнопку на пульте: у себя напрямую, у ведущего — через рой.
    pub async fn music_control(&self, command: PlayerCommand) -> Result<()> {
        let Some((space, channel)) = self.net.media().active() else {
            return Err(anyhow!("сначала надо войти в звонок"));
        };
        let Some(state) = self.ctx.player_of(space) else {
            return Err(anyhow!("в комнате ничего не играет"));
        };
        if state.host == self.ctx.identity.id() {
            return player::control(command.into());
        }
        self.net
            .publish_player_command(space, state.host, channel, command)
            .await
    }

    /// Нам нажали кнопку. Исполняем, только если ведущий и правда мы.
    pub fn player_command(&self, command: PlayerCommand) {
        if self.music.lock().is_none() {
            return;
        }
        if let Err(err) = player::control(command.into()) {
            tracing::warn!(%err, "пульт не сработал");
        }
    }

    /// Подтверждать состояние плеера, пока трансляция жива.
    fn beat_player(self: Arc<Self>) {
        use std::sync::atomic::Ordering;
        if self.music_beating.swap(true, Ordering::SeqCst) {
            return; // цикл уже идёт и подхватит новую трансляцию сам
        }
        tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(PLAYER_BEAT);
            loop {
                ticker.tick().await;
                let Some(state) = ({
                    let music = self.music.lock();
                    music.as_ref().map(|music| {
                        (
                            music.space,
                            PlayerState {
                                host: self.ctx.identity.id(),
                                channel: music.channel,
                                source: music.source.clone(),
                                // Состояние берём из самого звука, а не из
                                // того, что когда-то нажали: музыку могли
                                // остановить и мимо нас, прямо в приложении.
                                playing: music.tap.sounding(),
                                ts: now_ms(),
                            },
                        )
                    })
                }) else {
                    self.music_beating.store(false, Ordering::SeqCst);
                    break; // трансляцию выключили
                };
                let (space, state) = state;
                // Сначала себе, потом остальным.
                //
                // Рой устроен так, что отправитель своих же сообщений не
                // получает, — и ведущий оставался единственным, кто панели
                // общего плеера не видел вовсе. Собственную музыку он включал
                // вслепую: кнопки появлялись у всех, кроме него.
                self.ctx.note_player(space, Some(state.clone()));
                if let Err(err) = self.net.publish_player(space, Some(state)).await {
                    tracing::debug!(%err, "состояние плеера не ушло");
                }
            }
        });
    }

    /// Кто из участников в каком голосовом канале — для списка справа.
    pub fn voice_map(&self, space: SpaceId) -> Vec<(Id, Id)> {
        self.ctx
            .presence_of(space)
            .into_iter()
            .filter_map(|p| p.voice.map(|channel| (p.author, channel)))
            .collect()
    }

    // ── вложения ────────────────────────────────────────────────────────────

    /// Подготовить локальный файл к отправке: посчитать хеш и положить в
    /// хранилище вложений. Сами байты уедут получателю по требованию.
    pub async fn attach(&self, path: &Path) -> Result<Attachment> {
        crate::net::import_blob(&self.ctx, path).await
    }

    /// Скачать вложение у того, у кого оно есть.
    /// Открыть вложение системной программой — или показать в папке.
    ///
    /// Файл в хранилище лежит под хешем, без расширения, и система не знала бы,
    /// чем его открыть. Поэтому копия с настоящим именем кладётся в `opened/`
    /// рядом с хранилищем. Исполняемое не запускаем: чужой `.exe` открылся бы
    /// одним нажатием — такое только показываем в папке.
    pub async fn open_attachment(
        &self,
        space: SpaceId,
        hash: Id,
        name: &str,
        reveal: bool,
    ) -> Result<()> {
        let stored = std::path::PathBuf::from(self.download(space, hash).await?);
        let copy = crate::files::named_copy(&stored, &hash.short(), name)?;
        if reveal || crate::files::is_executable(name) {
            crate::files::reveal(&copy)
        } else {
            crate::files::open(&copy)
        }
    }

    /// Открыть микрофон и колонки ядром. Имена — из настроек, пусто — системные.
    pub fn start_native_audio(&self, mic: Option<String>, speaker: Option<String>) -> Result<()> {
        let notices = self.ctx.notices.clone();
        let on_level = std::sync::Arc::new(move |rms: f32| {
            let _ = notices.send(crate::net::Notice::MicLevel { rms });
        });
        self.native_audio.start(&self.audio, on_level, mic, speaker)
    }

    /// Положить вложение в системный буфер — как Ctrl+C на файле в проводнике.
    #[cfg(mobile)]
    pub async fn copy_attachment(&self, _space: SpaceId, _hash: Id, _name: &str) -> Result<()> {
        Err(anyhow!("На телефоне используйте сохранение файла"))
    }

    #[cfg(mobile)]
    pub async fn paste_attachments(&self) -> Result<Vec<Attachment>> {
        Ok(Vec::new())
    }

    #[cfg(desktop)]
    pub async fn copy_attachment(&self, space: SpaceId, hash: Id, name: &str) -> Result<()> {
        let stored = std::path::PathBuf::from(self.download(space, hash).await?);
        let copy = crate::files::named_copy(&stored, &hash.short(), name)?;
        let is_image = crate::files::is_image(name);
        tokio::task::spawn_blocking(move || crate::clip::write(&copy, is_image)).await?
    }

    /// Прикрепить то, что лежит в системном буфере: файлы или картинку.
    #[cfg(desktop)]
    pub async fn paste_attachments(&self) -> Result<Vec<Attachment>> {
        let pasted = tokio::task::spawn_blocking(crate::clip::read).await??;
        match pasted {
            crate::clip::Pasted::Files(paths) => {
                let mut out = Vec::with_capacity(paths.len());
                for path in paths {
                    out.push(self.attach(&path).await?);
                }
                Ok(out)
            }
            crate::clip::Pasted::Png(bytes) => {
                let dir =
                    std::env::temp_dir().join(format!("bred-paste-{:016x}", rand::random::<u64>()));
                let result = async {
                    tokio::fs::create_dir_all(&dir).await?;
                    let path = dir.join("вставка.png");
                    tokio::fs::write(&path, bytes).await?;
                    self.attach(&path).await
                }
                .await;
                let _ = tokio::fs::remove_dir_all(&dir).await;
                Ok(vec![result?])
            }
            crate::clip::Pasted::Nothing => Ok(Vec::new()),
        }
    }

    pub async fn download(&self, space: SpaceId, hash: Id) -> Result<String> {
        if let Some(path) = self.store.blob_path(hash)? {
            if path.exists() {
                return Ok(path.to_string_lossy().to_string());
            }
        }
        let meta = self
            .store
            .attachment(hash)?
            .ok_or_else(|| anyhow!("вложение неизвестно"))?;
        let holders = self.store.attachment_holders(hash)?;

        let path = self
            .net
            .fetch_blob(space, hash, meta.size, &holders, false)
            .await?;
        let _ = self
            .ctx
            .notices
            .send(Notice::Applied { space, event: hash });
        Ok(path.to_string_lossy().to_string())
    }

    /// Удалить канал у всех участников вместе с его перепиской.
    pub async fn delete_channel(&self, space: SpaceId, channel: Id) -> Result<()> {
        self.commit_and_publish(space, EventKind::ChannelDelete { channel })
            .await?;
        Ok(())
    }

    pub fn mark_read(&self, channel: Id) -> Result<()> {
        self.store.mark_read(channel)
    }

    pub async fn typing(&self, space: SpaceId, channel: Id) -> Result<()> {
        self.net.publish_typing(space, channel).await
    }

    // ── участники ───────────────────────────────────────────────────────────

    /// Список участников: то, что видели в истории, плюс отметка «в сети»
    /// из эфемерного присутствия.
    pub fn members(&self, space: SpaceId) -> Result<Vec<MemberRow>> {
        let online = self.ctx.presence_of(space);
        let mut rows = self.store.members(space)?;

        for row in rows.iter_mut() {
            if let Some(p) = online.iter().find(|p| p.author == row.id) {
                row.online = true;
                if !p.nick.is_empty() {
                    row.nick = p.nick.clone();
                }
            }
            if row.nick.is_empty() {
                row.nick = row.id.short();
            }
        }
        // Свой профиль в списке участников должен быть всегда.
        if !rows.iter().any(|r| r.id == self.me()) {
            rows.push(MemberRow {
                id: self.me(),
                nick: self.nick(),
                avatar: load_avatar(&self.store).ok().flatten(),
                dh: Some(self.dh_public()),
                online: true,
                last_seen: now_ms(),
                role: self
                    .store
                    .role(space, self.me())
                    .unwrap_or(crate::store::Role::Member),
            });
        }
        // Модератору нужны все ключи устройств для управления доступом.
        if self.store.role(space, self.me())? == crate::store::Role::Member {
            rows.sort_by_key(|row| (row.id != self.me(), !row.online));
            let mut accounts = std::collections::HashSet::new();
            rows.retain(|row| match self.store.account_of(row.id) {
                Ok(Some(account)) => accounts.insert(account),
                _ => true,
            });
        }
        rows.sort_by(|a, b| b.online.cmp(&a.online).then(a.nick.cmp(&b.nick)));
        Ok(rows)
    }

    pub async fn set_nick(&self, nick: &str) -> Result<()> {
        let nick = validate_name(nick, "имя")?;
        save_nick(&self.store, &nick)?;
        for space in self.ctx.space_list() {
            self.commit_and_publish(
                space.id,
                EventKind::Profile {
                    nick: nick.clone(),
                    avatar: load_avatar(&self.store)?,
                    dh: Some(self.dh_public()),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Поставить картинку профиля. Файл кладём в хранилище вложений и
    /// рассылаем новый профиль во все пространства, где мы состоим.
    pub async fn set_avatar(&self, path: &Path) -> Result<Attachment> {
        let attachment = self.attach(path).await?;
        if !attachment.mime.starts_with("image/") {
            return Err(anyhow!("аватаром может быть только картинка"));
        }
        save_avatar(&self.store, attachment.hash)?;

        let nick = self.nick();
        for space in self.ctx.space_list() {
            self.commit_and_publish(
                space.id,
                EventKind::Profile {
                    nick: nick.clone(),
                    avatar: Some(attachment.hash),
                    dh: Some(self.dh_public()),
                },
            )
            .await?;
        }
        Ok(attachment)
    }

    async fn announce_profile(&self, space: SpaceId) -> Result<()> {
        self.publish_device(space).await?;
        let nick = self.nick();
        self.commit_and_publish(
            space,
            EventKind::Profile {
                nick,
                avatar: load_avatar(&self.store)?,
                dh: Some(self.dh_public()),
            },
        )
        .await?;
        Ok(())
    }

    // ── запись в лог ────────────────────────────────────────────────────────

    /// Создаёт собственное событие: подписывает, кладёт в лог, рассылает.
    ///
    /// Порядок важен: сначала локальная запись, потом сеть. Отправленное
    /// сообщение обязано появиться в своей ленте мгновенно, даже если сейчас
    /// нет ни одного соседа — соседи получат его при первой же встрече.
    async fn commit_and_publish(&self, space: SpaceId, kind: EventKind) -> Result<SignedEvent> {
        let signed = self.ctx.commit(space, kind)?;
        if let Err(err) = self.net.publish_event(space, &signed).await {
            // Не откатываем: событие уже в логе и уедет при досинхронизации.
            tracing::warn!(%err, "событие не ушло в сеть, разойдётся позже");
        }
        // Последствия — после рассылки: раздачу нового ключа надо успеть
        // отправить в старый рой, пока мы сами в нём.
        self.ctx.settle(&signed.event);
        Ok(signed)
    }
}

/// Каталог данных — тот, где лежит база.
pub fn data_dir_of(db_path: &Path) -> &Path {
    db_path.parent().unwrap_or_else(|| Path::new("."))
}

/// Тип картинки по её первым байтам.
///
/// Расширение и запись в логе могут врать или отсутствовать, а сигнатура — нет.
fn sniff_mime(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'<', b's', b'v', b'g', ..] | [b'<', b'?', b'x', b'm', b'l', ..] => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn validate_name(value: &str, what: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{what} не может быть пустым"));
    }
    if trimmed.chars().count() > 64 {
        return Err(anyhow!("{what} длиннее 64 символов"));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_is_recognised_by_signature() {
        // Расширение и запись в логе могут врать, сигнатура — нет.
        assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\n"), "image/png");
        assert_eq!(sniff_mime(b"GIF89a..."), "image/gif");
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(sniff_mime(b"RIFF\x00\x00\x00\x00WEBPVP8 "), "image/webp");
        assert_eq!(sniff_mime(b"\x00\x01\x02"), "application/octet-stream");
        assert_eq!(sniff_mime(b""), "application/octet-stream");
    }

    #[test]
    fn name_validation_trims_and_rejects_empty() {
        assert_eq!(validate_name("  общий  ", "имя").unwrap(), "общий");
        assert!(validate_name("   ", "имя").is_err());
        assert!(validate_name(&"я".repeat(65), "имя").is_err());
    }
}
