//! Сетевой слой БРЕД.
//!
//! Три пути доставки, все без нашего сервера:
//!   1. локальная сеть — UDP-маячок, прямое QUIC-соединение;
//!   2. интернет — пробивка NAT средствами iroh, тоже прямое соединение;
//!   3. релей n0 — только если пробить NAT не удалось. Через него едет
//!      зашифрованный поток, содержимое релею недоступно.
//!
//! Живые события расходятся по gossip-рою, история догоняется отдельным
//! протоколом (см. [`sync`]).

pub mod blobs;
pub mod bypass;
pub mod ctx;
pub mod dns;
mod hint;
pub mod invite;
mod lan;
pub mod link;
pub mod media;
pub mod quality;
pub mod ring;
pub mod sync;
pub mod wire;

pub use blobs::import as import_blob;
pub use ctx::{Change, Ctx, Notice};
pub use media::{Media, Track};

use anyhow::Result;
use iroh::{
    address_lookup::memory::MemoryLookup, endpoint::presets, protocol::Router, Endpoint,
    EndpointAddr, EndpointId,
};
use iroh_gossip::{
    api::{Event as GossipEvent, GossipSender},
    net::{Gossip, GOSSIP_ALPN},
    proto::TopicId,
};
use n0_future::StreamExt;
use parking_lot::RwLock;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use crate::domain::{now_ms, SignedEvent, Space, SpaceId};

/// Настройка «Скрывать мой IP». Читается при запуске сети.
pub const HIDE_IP_SETTING: &str = "privacy.hide_ip";

pub fn hide_ip_enabled(store: &crate::store::Store) -> bool {
    store
        .get_setting(HIDE_IP_SETTING)
        .ok()
        .flatten()
        .is_some_and(|v| v == [1])
}
use wire::{Broadcast, Presence};

/// Сколько ждём, пока узел вообще возьмёт трубку.
///
/// Отдельно от срока на сам файл: узла может не быть в сети, и тогда попытка
/// должна отваливаться быстро — иначе очередь из пяти мёртвых адресов съедает
/// минуту, а человек всё это время смотрит на пустое место вместо картинки.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);

/// Сколько готовы ждать ретранслятора, чтобы позвать соседей ещё раз.
///
/// Это не пауза перед подпиской — подписка идёт сразу. Ожидание нужно только
/// затем, чтобы повторить зов, когда до интернет-соседей станет возможно
/// дозвониться. В локальной сети без интернета оно просто истекает, никого не
/// задерживая.
const STARTUP_WAIT: Duration = Duration::from_secs(20);

/// С чего начинаем звать соседей, оставшись одни, и чем заканчиваем.
///
/// Раньше здесь стояли фиксированные двадцать секунд — столько узел и молчал
/// после неудачного входа, показывая пустое пространство. Первая попытка теперь
/// через полсекунды, а редкими они становятся, только если стучаться и правда
/// некуда.
const REJOIN_MIN: Duration = Duration::from_millis(500);
/// Двадцать секунд здесь стоили ровно того же, чего стоили при запуске: столько
/// оставшийся один узел молчал, пока собеседник открывал приложение. Шесть —
/// это верхняя граница ожидания, а не средняя: обе стороны зовут навстречу.
const REJOIN_MAX: Duration = Duration::from_secs(6);

/// Как часто сверяем историю с соседями.
///
/// Это страховка от единственной потерянной рассылки, а не основной путь
/// доставки: обычное сообщение приезжает через рой за доли секунды. Пять секунд
/// — это верхняя граница задержки в худшем случае, и она же предел того, как
/// долго человек смотрит на пустое место, не понимая, почему собеседник
/// «печатает» в никуда.
const SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// Через сколько кругов сверки обходим всех известных, а не только соседей.
///
/// Соседей по рою мало и они меняются; знакомых больше, и среди них почти
/// всегда есть кто-то, у кого нужное событие уже есть.
const POSTMAN_EVERY: u32 = 6;

/// Кого почтальон считает «недавно бывшим в сети».
///
/// Раньше он обходил всех знакомых подряд, включая тех, кто не открывал
/// приложение неделями. Каждый такой дозвон — это поиск адреса по справочникам
/// и распределённой таблице, пробивка NAT вслепую и таймаут, раз в полминуты на
/// каждого. Всё это шло по тому же узлу, что и звонок, и звук от этого
/// заикался. Присутствие пишется на диск раз в полминуты, так что десяти минут
/// с запасом хватает, чтобы не потерять ушедшего ненадолго.
const POSTMAN_RECENT_MS: i64 = 10 * 60 * 1000;

/// Как часто маячок локалки может заводить сверку с одним и тем же соседом.
///
/// Маячок кричит раз в две секунды, и раньше каждый крик означал полный обмен
/// историей и повторное приглашение в рой — с соседом, который и так на связи.
const LAN_SYNC_EVERY: Duration = Duration::from_secs(15);

/// Сколько сообщений роя от одного человека пропускаем за раз и с какой
/// скоростью запас восстанавливается.
///
/// Удар сердца — раз в три секунды, «печатает» — раз в пару, событие — когда
/// человек что-то пишет. Восемь в секунду с запасом в сорок — это далеко за
/// пределами живого человека и далеко до потопа, которым один участник мог
/// бы завалить всех остальных.
const FLOOD_BURST: f64 = 40.0;
const FLOOD_RATE: f64 = 8.0;

/// Как часто может срабатывать реакция на смену сети.
///
/// Внешний адрес за NAT провайдера (а в России это почти всегда так) прыгает
/// с порта на порт от проверки к проверке. Раньше каждый такой прыжок считался
/// сменой сети: рвались соединения досинхронизации и шёл дозвон до всех
/// знакомых сразу — каждые три секунды, посреди разговора.
const NETWORK_CHANGE_COOLDOWN: Duration = Duration::from_secs(30);

/// Как часто напоминаем о себе соседям по пространству.
///
/// Раньше было десять секунд, и столько же человек смотрел на список, где
/// собеседника ещё нет, хотя приложение у того уже открыто. Удар сердца — это
/// десяток-другой байт под своим именем и адресом: три секунды стоят дёшево, а
/// разница между «появился сразу» и «появился когда-нибудь» — вся.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(3);

/// Как часто выбрасываем тех, кто пропал без прощания.
///
/// Вдвое чаще, чем срок годности присутствия: иначе ушедший висит «в сети» ещё
/// целый период после того, как протух.
const SWEEP_INTERVAL: Duration = Duration::from_secs(2);

/// Файлы не больше этого ядро тянет само, сразу как узнало о них. Крупнее —
/// по нажатию: полгигабайта, которые никто не открывал, качать незачем.
const EAGER_BLOB: u64 = 64 * 1024 * 1024;
/// За какой срок сообщения подтягиваем их файлы сами. Старше — по нажатию.
const EAGER_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Сколько файлов тянем в фоне одновременно.
const BLOB_PARALLEL: usize = 3;
/// Сколько держателей спрашиваем разом.
const BLOB_WAVE: usize = 4;
/// Сколько раз продолжаем оборвавшуюся загрузку, прежде чем сдаться до
/// следующего раза.
const BLOB_RESUMES: u32 = 6;
/// Как часто фоновая подкачка просыпается без повода — на случай, если
/// держатель вернулся в сеть, а новых событий нет.
const BLOB_SWEEP: Duration = Duration::from_secs(15);
/// Паузы между попытками достать один файл. Держателя чаще всего просто нет
/// в сети: стучаться к нему каждые пятнадцать секунд часами бессмысленно.
const BLOB_BACKOFF: [Duration; 4] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];

pub struct Net {
    pub links: link::Links,
    endpoint: Endpoint,
    gossip: Gossip,
    lookup: MemoryLookup,
    ctx: Arc<Ctx>,
    media: Arc<Media>,
    senders: RwLock<HashMap<SpaceId, GossipSender>>,
    /// Живые соседи по каждому пространству. Пусто — значит мы отрезаны и
    /// надо звать заново: сам рой этого не сделает.
    neighbors: RwLock<HashMap<SpaceId, std::collections::HashSet<EndpointId>>>,
    addr_bytes: Arc<RwLock<Vec<u8>>>,
    /// Живые соединения досинхронизации, по одному на соседа.
    ///
    /// Сверка ходит к каждому соседу каждые пять секунд. Пока соединение
    /// поднималось заново на каждую, это была непрерывная фоновая долбёжка
    /// рукопожатиями — и она приходилась на тот же endpoint, по которому идёт
    /// звонок.
    sync_pool: parking_lot::Mutex<HashMap<EndpointId, iroh::endpoint::Connection>>,
    /// Соединения для файлов, по одному на держателя.
    blob_client: Arc<blobs::BlobClient>,
    /// Замок на каждый качающийся файл.
    blob_locks: parking_lot::Mutex<HashMap<crate::domain::Id, Arc<tokio::sync::Mutex<()>>>>,
    /// Фоновая подкачка: сколько раз не вышло, когда снова и идёт ли сейчас.
    blob_retry: parking_lot::Mutex<HashMap<crate::domain::Id, (u32, std::time::Instant, bool)>>,
    /// С кем сверка идёт прямо сейчас.
    ///
    /// Она заводится из трёх мест сразу: по появлению соседа, по часам и по
    /// маячку локальной сети. Без этого замка все три шли параллельно и втроём
    /// спрашивали у человека одно и то же.
    syncing: parking_lot::Mutex<std::collections::HashSet<(SpaceId, EndpointId)>>,
    /// Когда маячок локалки в последний раз заводил сверку с соседом.
    lan_synced: parking_lot::Mutex<HashMap<EndpointId, std::time::Instant>>,
    /// Запас сообщений роя у каждого отправителя — защита от потопа.
    flood: parking_lot::Mutex<HashMap<(SpaceId, crate::domain::Id), (f64, std::time::Instant)>>,
    /// Поколение подписки на рой. После смены ключа рой другой, и циклы
    /// прежней подписки должны замолчать, а не жить рядом с новыми.
    generation: parking_lot::Mutex<HashMap<SpaceId, u64>>,
    /// Скрываем ли свой IP: связь только через ретранслятор, маячок молчит.
    hide_ip: bool,
    /// Где мы прямо сейчас меняем ключ, известный исключённому.
    rotating: parking_lot::Mutex<std::collections::HashSet<SpaceId>>,
    stopping: AtomicBool,
    _router: Router,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RelayPhase {
    Dialing,
    Online,
    Failed,
}

impl RelayPhase {
    fn failure_after(self, previous: Option<Self>) -> bool {
        match self {
            Self::Online => false,
            Self::Dialing => previous == Some(Self::Online),
            Self::Failed => previous != Some(Self::Failed),
        }
    }
}

/// При повторных обрывах одного ретранслятора даём остальным шанс.
/// Меняем только список штатных серверов iroh, не включая прямые соединения.
async fn watch_relay(endpoint: Endpoint) {
    use iroh::Watcher;
    use tokio::time::Instant;
    let mut changes = endpoint.home_relay_status().stream();
    let mut failures = HashMap::new();
    let mut previous = HashMap::new();
    loop {
        let statuses = tokio::select! {
            _ = endpoint.closed() => return,
            Some(statuses) = changes.next() => statuses,
            else => return,
        };
        // Снимок Connecting может сменить Disconnected до чтения watcher.
        // Учитываем потерю установленной связи один раз, даже без last_error.
        let mut failed = None;
        for status in statuses {
            let url = status.url().clone();
            let phase = if status.is_connected() {
                RelayPhase::Online
            } else if status.last_error().is_some() {
                RelayPhase::Failed
            } else {
                RelayPhase::Dialing
            };
            if phase.failure_after(previous.insert(url.clone(), phase)) {
                failed = Some(url);
            }
        }
        let Some(url) = failed else { continue };
        let now = Instant::now();
        let times: &mut Vec<Instant> = failures.entry(url.clone()).or_default();
        times.retain(|at| now.duration_since(*at) < Duration::from_secs(30));
        times.push(now);
        if times.len() < 3 {
            continue;
        }
        failures.clear();
        if let Some(config) = endpoint.remove_relay(&url).await {
            tracing::warn!(%url, "повторные обрывы, пробуем резервный ретранслятор");
            // Держим адрес в резерве только пока замена действительно работает.
            let until = Instant::now() + Duration::from_secs(120);
            loop {
                tokio::select! {
                    _ = endpoint.closed() => return,
                    _ = tokio::time::sleep_until(until) => break,
                    _ = tokio::time::sleep(Duration::from_secs(8)) => {}
                }
                if !endpoint
                    .home_relay_status()
                    .get()
                    .iter()
                    .any(|s| s.is_connected() && s.url() != &url)
                {
                    break;
                }
            }
            endpoint.insert_relay(url, config).await;
        }
    }
}

impl Net {
    /// Поднимает узел: endpoint, gossip, приём досинхронизации, локальный маячок.
    pub async fn spawn(ctx: Arc<Ctx>) -> Result<Arc<Self>> {
        // Мимо VPN — до того, как iroh создаст первый сокет: привязка
        // применяется к каждому новому сокету, старые она не трогает.
        let direct = bypass::engage().await;
        if let Some(interface) = direct.clone() {
            bypass::track(interface);
        }
        let lookup = MemoryLookup::new();
        let mut builder = Endpoint::builder(presets::N0)
            .secret_key(ctx.identity.secret().clone())
            // Своё разрешение имён: по умолчанию оно идёт голым UDP мимо системы,
            // и в сетях с туннелями и фильтрами отваливается первым, унося с
            // собой ретранслятор, поиск соседей и, следом, всю связь.
            .dns_resolver(dns::resolver(ctx.store.clone()))
            .address_lookup(lookup.clone());

        // Только через ретранслятор: прямые пути отключены, и собеседники видят
        // адрес ретранслятора, а не наш. Включается в настройках («Скрывать мой
        // IP») или переменной окружения — для проверок: на одной машине прямой
        // путь есть всегда, и поломка интернет-пути в тестах остаётся невидимой.
        let hide_ip = std::env::var("BRED_RELAY_ONLY").is_ok() || hide_ip_enabled(&ctx.store);
        if hide_ip {
            tracing::info!("прямые соединения отключены, работаем только через ретранслятор");
            builder = builder.clear_ip_transports();
        }

        let endpoint = builder.bind().await?;

        // Mainline разрешает имена начальных узлов синхронно. Медленный DNS
        // не должен задерживать открытие базы, UI и подключение к ретранслятору.
        let secret = ctx.identity.secret().clone();
        let endpoint_for_dht = endpoint.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                iroh_mainline_address_lookup::DhtAddressLookup::builder()
                    .secret_key(secret)
                    .build()
            })
            .await;
            match result {
                Ok(Ok(dht)) => {
                    if let Ok(services) = endpoint_for_dht.address_lookup() {
                        services.add(dht);
                    }
                }
                Ok(Err(err)) => tracing::warn!(%err, "распределённый каталог адресов недоступен"),
                Err(err) => tracing::warn!(%err, "не удалось запустить поиск адресов"),
            }
        });

        if !hide_ip {
            hint::watch(endpoint.clone());
        }

        let gossip = Gossip::builder().spawn(endpoint.clone());
        // Приёму гостей нужна сама сеть — разослать запись о входе. Сети ещё
        // нет, поэтому ссылку на неё кладём после запуска.
        let host: Arc<std::sync::OnceLock<std::sync::Weak<Net>>> = Arc::default();
        let media = Media::new(ctx.clone(), endpoint.clone());
        if let Some(interface) = direct {
            let media = media.clone();
            bypass::guard(endpoint.clone(), interface, move || {
                media.active().is_some() && !media.connected().is_empty()
            });
        }
        let links = link::Links::default();
        let router = Router::builder(endpoint.clone())
            .accept(link::ALPN, links.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .accept(sync::SYNC_ALPN, sync::SyncProtocol::new(ctx.clone()))
            .accept(blobs::BLOB_ALPN, blobs::BlobProtocol::new(ctx.clone()))
            .accept(media::MEDIA_ALPN, media::MediaProtocol::new(media.clone()))
            .accept(
                ring::RING_ALPN,
                ring::RingProtocol::new(ctx.clone(), media.clone()),
            )
            .accept(
                invite::INVITE_ALPN,
                invite::InviteProtocol::new(ctx.clone(), host.clone()),
            )
            .spawn();

        // Свой адрес знаем сразу: маячок локальной сети пропускает такт, пока
        // адрес пуст, и первое «я здесь» уходило бы уже после паузы.
        let addr_bytes = Arc::new(RwLock::new(
            postcard::to_stdvec(&endpoint.addr()).unwrap_or_default(),
        ));

        let net = Arc::new(Self {
            links,
            endpoint,
            gossip,
            lookup,
            ctx,
            media,
            senders: RwLock::new(HashMap::new()),
            neighbors: RwLock::new(HashMap::new()),
            addr_bytes,
            sync_pool: parking_lot::Mutex::new(HashMap::new()),
            blob_client: Arc::new(blobs::BlobClient::default()),
            blob_locks: parking_lot::Mutex::new(HashMap::new()),
            blob_retry: parking_lot::Mutex::new(HashMap::new()),
            syncing: parking_lot::Mutex::new(std::collections::HashSet::new()),
            lan_synced: parking_lot::Mutex::new(HashMap::new()),
            flood: parking_lot::Mutex::new(HashMap::new()),
            generation: parking_lot::Mutex::new(HashMap::new()),
            hide_ip,
            rotating: parking_lot::Mutex::new(std::collections::HashSet::new()),
            stopping: AtomicBool::new(false),
            _router: router,
        });

        let _ = host.set(Arc::downgrade(&net));
        let weak = Arc::downgrade(&net);
        net.ctx.on_change(Box::new(move |change| {
            let Some(net) = weak.upgrade() else {
                return;
            };
            tokio::spawn(async move { net.respond(change).await });
        }));

        net.clone().sweep_presence();
        net.clone().watch_own_addr();
        tokio::spawn(watch_relay(net.endpoint.clone()));
        // Маячок локалки — это тоже «я здесь»: в режиме скрытого IP он молчит.
        if !hide_ip {
            net.clone().serve_lan();
        }
        net.clone().keep_swarm_alive();
        net.clone().keep_history_in_sync();
        net.clone().keep_blobs_fetched();

        // Подписываемся на рой сразу, не дожидаясь ретранслятора.
        //
        // Раньше здесь стояло ожидание до двадцати секунд. Объяснялось оно тем,
        // что неудачный первый дозвон отрезает узел насовсем: рой восстанавливает
        // связи из пассивного набора, а при свежем запуске тот пуст. Это перестало
        // быть правдой, как только повторный зов пошёл с быстрым backoff, — а
        // цена ожидания оставалась всегда.
        //
        // Хуже всего она была там, где ретранслятора нет по определению.
        // `reachable()` требует ретранслятор или неместный адрес; в локальной
        // сети без интернета он не станет истинным никогда, и двадцать секунд
        // простоя случались на каждом запуске — включая тот, где все собеседники
        // сидят за соседним столом.
        let opening = net.clone();
        tokio::spawn(async move {
            for space in opening.ctx.space_list() {
                if let Err(err) = opening.join(space.clone()).await {
                    tracing::warn!(space = %space.id.short(), %err, "не удалось подключиться к пространству");
                }
            }
            // Точки входа из интернета до появления ретранслятора недостижимы:
            // как только он поднялся — зовём соседей ещё раз. Обычно это пара
            // секунд, а не двадцать.
            if opening.wait_reachable(STARTUP_WAIT).await {
                opening.rejoin_lonely_spaces().await;
            }
        });

        Ok(net)
    }

    pub fn media(&self) -> &Arc<Media> {
        &self.media
    }

    /// Закрыть узел по-человечески: попрощаться с соседями и отпустить сокет.
    ///
    /// Просто уронить `Net` мало — соединения продолжают жить в фоновых задачах
    /// iroh, и снаружи узел ещё какое-то время выглядит доступным. Для тестов
    /// это разница между «проверили обрыв» и «ничего не проверили».
    pub async fn shutdown(&self) {
        // Закрытие endpoint асинхронно. Запрещаем повторный вход до очистки подписок.
        self.stopping.store(true, Ordering::Release);
        self.media.leave();
        self.senders.write().clear();
        for (_, connection) in self.sync_pool.lock().drain() {
            connection.close(0u32.into(), "выключаемся".as_bytes());
        }
        self.endpoint.close().await;
    }

    /// Немедленно сообщить о себе. Вызывается при входе и выходе из звонка:
    /// ждать очередного удара сердца — это до десяти секунд, за которые
    /// собеседники не увидят, что мы подключились.
    pub async fn announce_presence(&self, space: SpaceId) -> Result<()> {
        self.publish(space, &Broadcast::Presence(self.presence_for(space)))
            .await
    }

    fn presence_for(&self, space: SpaceId) -> Presence {
        let nick = crate::identity::load_nick(&self.ctx.store, self.ctx.identity.id())
            .unwrap_or_else(|_| self.ctx.identity.id().short());
        Presence {
            author: self.ctx.identity.id(),
            // Адрес едет вместе с присутствием: без него до человека нельзя
            // дозвониться напрямую за файлом или за видео.
            addr: self.addr_now(),
            nick,
            // Голосовой канал показываем только соседям по тому же пространству.
            voice: self
                .media
                .active()
                .filter(|(active, _)| *active == space)
                .map(|(_, channel)| channel),
            ts: now_ms(),
        }
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Последний известный адрес — им пользуются маячок и индикатор сети.
    pub fn addr_bytes(&self) -> Vec<u8> {
        self.addr_bytes.read().clone()
    }

    /// Адрес прямо сейчас, для ссылки-приглашения.
    ///
    /// Кеш обновляется раз в три секунды, и в первые секунды после запуска он
    /// пуст — ссылка, сделанная в этот момент, оказалась бы без точки входа,
    /// и друг не смог бы подключиться через интернет.
    pub fn addr_now(&self) -> Vec<u8> {
        postcard::to_stdvec(&self.endpoint.addr()).unwrap_or_else(|_| self.addr_bytes())
    }

    /// Видно ли нас из интернета: есть ретранслятор или неместный IP.
    ///
    /// Раньше признак «в сети» считался по непустоте адреса — а он непуст
    /// всегда, там как минимум наш идентификатор. Индикатор горел зелёным даже
    /// когда до нас было не дозвониться ниоткуда, кроме своей же квартиры.
    pub fn reachable(&self) -> bool {
        self.endpoint.addr().addrs.iter().any(|addr| match addr {
            iroh::TransportAddr::Relay(_) => true,
            iroh::TransportAddr::Ip(socket) => !is_local(&socket.ip()),
            _ => false,
        })
    }

    /// Подождать, пока станем доступны извне.
    ///
    /// Сразу после запуска у узла есть только адреса домашней сети: выбор
    /// ретранслятора занимает пару секунд. Ссылка, снятая в этот промежуток,
    /// уводит собеседника в его собственную локалку.
    pub async fn wait_reachable(&self, limit: Duration) -> bool {
        if self.reachable() {
            return true;
        }
        tokio::time::timeout(limit, self.endpoint.online())
            .await
            .is_ok()
    }

    /// Вход в уже известное пространство при запуске.
    ///
    /// Точками входа берём тех, с кем уже общались. Рой gossip сам никого не
    /// набирает: с пустым списком узел молча ждёт, пока наберут его. В локальной
    /// сети эту роль берёт на себя UDP-маячок, а через интернет — никто, и
    /// после перезапуска каждый оставался один в пространстве и в звонке, хотя
    /// приложение бодро показывало «в сети». Ссылка-приглашение при этом не
    /// спасала: она срабатывает ровно один раз, пока приложение не закрыли.
    pub async fn join(self: &Arc<Self>, space: Space) -> Result<()> {
        let known = self.ctx.store.known_peers(space.id).unwrap_or_default();
        let mut ids = Vec::new();
        let mut addrs = Vec::new();
        for (peer, addr) in known {
            // Идентификатор годится и сам по себе: адрес по нему ищется в
            // публичном справочнике. Сохранённый адрес — запасной путь на
            // случай, если этот справочник в сети недоступен.
            if let Some(id) = EndpointId::from_bytes(&peer.0)
                .ok()
                .filter(|id| *id != self.endpoint.id())
            {
                ids.push(id);
            }
            if let Some(raw) = addr {
                addrs.push(raw);
            }
        }
        self.join_with(space, &addrs, ids).await
    }

    /// Вход по приглашению: `bootstrap` — сериализованные адреса пригласившего.
    ///
    /// Без них новичок в интернете никого бы не нашёл: рой gossip умеет
    /// разрастаться, но кто-то должен быть первым, к кому подключиться.
    /// В локалке эту роль берёт на себя UDP-маячок, а через интернет — вот эти
    /// адреса из ссылки.
    pub async fn join_via(self: &Arc<Self>, space: Space, bootstrap: &[Vec<u8>]) -> Result<()> {
        self.join_with(space, bootstrap, Vec::new()).await
    }

    async fn join_with(
        self: &Arc<Self>,
        space: Space,
        bootstrap: &[Vec<u8>],
        extra: Vec<EndpointId>,
    ) -> Result<()> {
        anyhow::ensure!(!self.stopping.load(Ordering::Acquire), "узел закрывается");
        let mut entry_points = extra;
        for raw in bootstrap {
            let Ok(addr) = postcard::from_bytes::<EndpointAddr>(raw) else {
                continue;
            };
            if addr.id == self.endpoint.id() {
                continue;
            }
            // Кладём адрес в справочник, иначе gossip не сможет дозвониться:
            // идентификатор он знает, а как до него добраться — нет.
            self.lookup.add_endpoint_info(addr.clone());
            // И сразу на диск. Ссылка-приглашение срабатывает ровно один раз,
            // и пока пригласивший не напишет ни слова, в базе его нет: после
            // перезапуска новичок оставался в пространстве один навсегда.
            let _ = self.ctx.store.remember_peer_seen(
                space.id,
                crate::domain::Id(*addr.id.as_bytes()),
                "",
                Some(raw),
            );
            entry_points.push(addr.id);
        }
        entry_points.sort();
        entry_points.dedup();

        let topic = TopicId::from_bytes(space.topic());
        let subscription = self.gossip.subscribe(topic, entry_points.clone()).await?;
        let (sender, mut receiver) = subscription.split();

        let generation = self.next_generation(space.id);
        {
            let mut senders = self.senders.write();
            anyhow::ensure!(!self.stopping.load(Ordering::Acquire), "узел закрывается");
            senders.insert(space.id, sender);
        }

        let me = self.clone();
        let space_id = space.id;
        let key = space.key;
        tokio::spawn(async move {
            while let Some(event) = receiver.next().await {
                if !me.is_current(space_id, generation) {
                    break; // ключ сменился: этот рой больше не наш
                }
                match event {
                    Ok(GossipEvent::Received(message)) => {
                        me.on_message(space_id, &key, &message.content);
                    }
                    Ok(GossipEvent::NeighborUp(peer)) => {
                        tracing::debug!(peer = %peer.fmt_short(), "новый сосед");
                        me.neighbors
                            .write()
                            .entry(space_id)
                            .or_default()
                            .insert(peer);
                        me.clone().catch_up(space_id, peer);
                        // Рой не пересказывает новичку то, что разлетелось до
                        // его прихода, а присутствие живёт только в таких
                        // рассылках. Без немедленного ответа сосед узнавал бы о
                        // нас только со следующего удара сердца — и ровно
                        // столько же не видел бы, что мы сидим в его звонке.
                        let greeting = me.clone();
                        tokio::spawn(async move {
                            let _ = greeting.announce_presence(space_id).await;
                        });
                        let _ = me.ctx.notices.send(Notice::Net);
                    }
                    Ok(GossipEvent::NeighborDown(peer)) => {
                        if let Some(set) = me.neighbors.write().get_mut(&space_id) {
                            set.remove(&peer);
                        }
                        me.ctx
                            .drop_presence(space_id, crate::domain::Id(*peer.as_bytes()));
                        let _ = me.ctx.notices.send(Notice::Net);
                    }
                    Ok(GossipEvent::Lagged) => {
                        // Не успели вычитать поток — историю добираем досинхроном.
                        tracing::debug!(space = %space_id.short(), "отстали от роя");
                    }
                    Err(err) => {
                        tracing::debug!(%err, "поток gossip прерван");
                        break;
                    }
                }
            }
            // Старый поток может завершиться уже после смены ключа.
            let mut generations = me.generation.lock();
            if !me.stopping.load(Ordering::Acquire)
                && retire_generation(&mut generations, space_id, generation)
            {
                me.senders.write().remove(&space_id);
                me.neighbors.write().remove(&space_id);
                tracing::warn!(space = %space_id.short(), "поток gossip закрыт, повторим подписку");
            }
        });

        // Не ждём, пока рой сам заметит соседа: историю тянем сразу.
        for peer in entry_points {
            self.clone().catch_up(space.id, peer);
        }

        self.clone().heartbeat(space, generation);
        Ok(())
    }

    fn next_generation(&self, space: SpaceId) -> u64 {
        let mut all = self.generation.lock();
        let entry = all.entry(space).or_default();
        *entry += 1;
        *entry
    }

    fn is_current(&self, space: SpaceId, generation: u64) -> bool {
        self.generation.lock().get(&space).copied() == Some(generation)
    }

    /// Ответ на перемены во власти.
    async fn respond(self: Arc<Self>, change: Change) {
        match change {
            Change::Rekeyed(space) => {
                if let Err(err) = self.rekey(space).await {
                    tracing::warn!(%err, "не удалось перейти в рой нового ключа");
                }
                let _ = self.ctx.notices.send(Notice::Rekeyed { space });
            }
            Change::Compromised(space) => self.rotate_compromised(space).await,
            Change::Removed(space) => {
                let name = self.ctx.space(space).map(|s| s.name).unwrap_or_default();
                self.leave(space);
                if let Err(err) = self.ctx.store.forget_space(space) {
                    tracing::warn!(%err, "не удалось стереть пространство после исключения");
                }
                let _ = self.ctx.notices.send(Notice::Removed { space, name });
            }
        }
    }

    /// Ключ знает исключённый — сменить его, если это всё ещё так.
    ///
    /// Пауза со случайной длиной: администраторов может быть несколько, и
    /// сменить ключ одновременно попытались бы все. Первый успевший разошлёт
    /// раздачу, остальные после паузы увидят, что менять уже нечего.
    async fn rotate_compromised(self: &Arc<Self>, space: SpaceId) {
        if !self.rotating.lock().insert(space) {
            return;
        }
        let pause = std::time::Duration::from_millis(2_000 + rand::random::<u64>() % 6_000);
        tokio::time::sleep(pause).await;
        let result = async {
            if !self.ctx.store.key_compromised(space)? {
                return Ok(());
            }
            let kind = self.ctx.prepare_rotation(space)?;
            let signed = self.ctx.commit(space, kind)?;
            tracing::info!(space = %space.short(), "ключ знал исключённый — сменили");
            let _ = self.publish_event(space, &signed).await;
            self.ctx.settle(&signed.event);
            anyhow::Ok(())
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(%err, "не удалось сменить ключ, известный исключённому");
        }
        self.rotating.lock().remove(&space);
    }

    /// Переход в рой нового ключа: топик выводится из ключа, значит и рой
    /// теперь другой. Старый оставляем — там остались только те, кто ключ
    /// не получил.
    async fn rekey(self: &Arc<Self>, space: SpaceId) -> Result<()> {
        let Some(fresh) = self.ctx.space(space) else {
            return Ok(());
        };
        self.next_generation(space);
        self.senders.write().remove(&space);
        self.neighbors.write().remove(&space);
        self.join(fresh).await?;
        // Ключи звука выводятся из ключа пространства: звонок, начатый на
        // старом, перезаходим — иначе нас перестанут слышать.
        if let Some((active, channel)) = self.media.active() {
            if active == space {
                self.media.leave();
                self.media.join(space, channel);
                let _ = self.announce_presence(space).await;
            }
        }
        Ok(())
    }

    /// Скрываем ли сейчас свой IP.
    pub fn hides_ip(&self) -> bool {
        self.hide_ip
    }

    /// Постучаться по приглашению к участникам из ссылки.
    pub async fn knock(
        &self,
        ticket: &crate::domain::governance::Ticket,
    ) -> Result<invite::Admission> {
        invite::knock(&self.endpoint, ticket).await
    }

    /// Выйти из пространства: перестать слушать рой и забыть ключ.
    pub fn leave(&self, space: SpaceId) {
        self.next_generation(space);
        self.senders.write().remove(&space);
        self.neighbors.write().remove(&space);
        self.ctx.spaces.write().remove(&space);
        self.ctx.presence.write().remove(&space);
        // Если мы были в звонке этого пространства — звонка больше нет.
        if self.media.active().map(|(s, _)| s) == Some(space) {
            self.media.leave();
        }
    }

    /// Разослать событие лога соседям по пространству.
    pub async fn publish_event(&self, space: SpaceId, signed: &SignedEvent) -> Result<()> {
        self.publish(space, &Broadcast::Event(Box::new(signed.clone())))
            .await
    }

    /// Разослать состояние общего плеера. Зовётся ведущим по таймеру.
    pub async fn publish_player(
        &self,
        space: SpaceId,
        state: Option<wire::PlayerState>,
    ) -> Result<()> {
        self.publish(space, &Broadcast::Player(state)).await
    }

    /// Нажать кнопку на пульте ведущего.
    pub async fn publish_player_command(
        &self,
        space: SpaceId,
        to: crate::domain::Id,
        channel: crate::domain::ChannelId,
        command: wire::PlayerCommand,
    ) -> Result<()> {
        self.publish(
            space,
            &Broadcast::PlayerCommand {
                to,
                from: self.ctx.identity.id(),
                channel,
                command,
            },
        )
        .await
    }

    /// Доставить зов или отбой одному человеку — прямым соединением.
    pub async fn send_ring(&self, peer: crate::domain::Id, frame: &ring::RingFrame) -> Result<()> {
        let key = self
            .ctx
            .space(frame.space)
            .map(|s| s.key)
            .ok_or_else(|| anyhow::anyhow!("пространство не найдено"))?;
        let peer = EndpointId::from_bytes(&peer.0)?;
        ring::deliver(&self.endpoint, &key, peer, frame).await
    }

    pub async fn publish_typing(
        &self,
        space: SpaceId,
        channel: crate::domain::ChannelId,
    ) -> Result<()> {
        self.publish(
            space,
            &Broadcast::Typing {
                channel,
                author: self.ctx.identity.id(),
            },
        )
        .await
    }

    async fn publish(&self, space: SpaceId, message: &Broadcast) -> Result<()> {
        let Some(key) = self.ctx.space(space).map(|s| s.key) else {
            return Ok(());
        };
        let Some(sender) = self.senders.read().get(&space).cloned() else {
            return Ok(());
        };
        let sealed = wire::wrap(&key, space, &self.ctx.identity, message)?;
        sender.broadcast(sealed.into()).await?;
        Ok(())
    }

    /// Пропустить ли ещё одно сообщение от этого отправителя.
    fn admit(&self, space: SpaceId, author: crate::domain::Id) -> bool {
        let now = std::time::Instant::now();
        let mut flood = self.flood.lock();
        if flood.len() > 4096 {
            flood.retain(|_, (_, at)| now.duration_since(*at).as_secs() < 60);
        }
        let (tokens, at) = flood.entry((space, author)).or_insert((FLOOD_BURST, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * FLOOD_RATE).min(FLOOD_BURST);
        *at = now;
        if *tokens < 1.0 {
            return false;
        }
        *tokens -= 1.0;
        true
    }

    /// Разбор входящего сообщения роя.
    fn on_message(&self, space: SpaceId, key: &[u8; 32], raw: &[u8]) {
        let (sender, message) = match wire::unwrap(key, space, raw) {
            Ok(opened) => opened,
            Err(None) => return, // чужой ключ или мусор — в открытом рое это норма
            Err(Some(their)) => {
                // Версии разошлись. Молчать нельзя: со стороны это выглядит как
                // «человек онлайн, но его сообщения не приходят».
                let _ = self.ctx.notices.send(Notice::Version {
                    space,
                    theirs: their,
                    ours: wire::PROTOCOL,
                });
                return;
            }
        };
        if !self.admit(space, sender) {
            tracing::debug!(sender = %sender.short(), "слишком много сообщений — лишнее отброшено");
            return;
        }
        // Исключённый ещё помнит прежний ключ, пока его не сменили. Говорить
        // в пространстве он больше не может — даже на этом коротком отрезке.
        if self.ctx.is_removed(space, sender) {
            return;
        }
        // Подпись подтвердила, кто отправил. Дальше — что сообщение не выдаёт
        // себя за кого-то другого: присутствие, «печатает» и пульт обязаны
        // говорить от имени того, кто их подписал.
        let honest = match &message {
            Broadcast::Event(_) => true, // у события своя подпись автора
            Broadcast::Presence(presence) => presence.author == sender,
            Broadcast::Typing { author, .. } => *author == sender,
            Broadcast::Player(Some(state)) => state.host == sender,
            Broadcast::Player(None) => self
                .ctx
                .player_of(space)
                .is_none_or(|state| state.host == sender),
            Broadcast::PlayerCommand { from, .. } => *from == sender,
        };
        if !honest {
            tracing::warn!(sender = %sender.short(), "сообщение от чужого имени — отброшено");
            return;
        }
        match message {
            Broadcast::Event(signed) => {
                if let Err(err) = self.ctx.apply(&signed) {
                    tracing::warn!(%err, "не удалось применить событие");
                }
            }
            Broadcast::Presence(mut presence) => {
                // Запоминаем адрес — именно он позволяет дозвониться до человека,
                // не полагаясь на внешние службы имён. Но только его собственный:
                // чужой адрес с ретранслятором подсказчика увёл бы наш звонок
                // через этот ретранслятор — и показал бы ему наш IP, даже когда
                // мы его скрываем.
                let own = postcard::from_bytes::<EndpointAddr>(&presence.addr)
                    .ok()
                    .filter(|addr| addr.id.as_bytes() == &presence.author.0);
                match own {
                    Some(addr) if addr.id != self.endpoint.id() => {
                        self.lookup.add_endpoint_info(addr);
                    }
                    Some(_) => {}
                    None => presence.addr.clear(),
                }
                // Запись на диск — внутри `note_presence`: там видно, изменилось
                // ли что-нибудь с прошлого удара сердца, и большинство их до
                // базы не доходит вовсе.
                self.ctx.note_presence(space, presence);
            }
            Broadcast::Typing { channel, author } => {
                let nick = self.ctx.nick_of(space, author);
                let _ = self.ctx.notices.send(Notice::Typing {
                    space,
                    channel,
                    author,
                    nick,
                });
            }
            Broadcast::Player(state) => self.ctx.note_player(space, state),
            Broadcast::PlayerCommand {
                to,
                from,
                channel,
                command,
            } => {
                if to != self.ctx.identity.id() {
                    return;
                }
                // Пульт работает только изнутри комнаты: подпись говорит, кто
                // нажал, а присутствие — что он и правда сидит в этом канале.
                let inside = self
                    .ctx
                    .presence_of(space)
                    .into_iter()
                    .any(|p| p.author == from && p.voice == Some(channel));
                if !inside {
                    tracing::debug!("команда плеера снаружи комнаты — отброшена");
                    return;
                }
                let _ = self.ctx.notices.send(Notice::PlayerCommand { command });
            }
        }
    }

    /// Кого спрашивать про файл и в каком порядке.
    ///
    /// Автор — только первый кандидат, а не единственный. Байты есть у каждого,
    /// кто их однажды получил, и когда автор ушёл спать, файл всё равно лежит у
    /// соседей. Раньше список состоял из одного автора, и «отправка файлов не
    /// работает» означало ровно это: спросить было решительно некого.
    ///
    /// Сначала те, кто прямо сейчас на связи: у них ответ придёт за секунды,
    /// а не по таймауту.
    fn candidates(&self, space: SpaceId, holders: &[crate::domain::Id]) -> Vec<crate::domain::Id> {
        let me = self.ctx.identity.id();
        let online: std::collections::HashSet<_> = self
            .ctx
            .presence_of(space)
            .into_iter()
            .map(|p| p.author)
            .collect();

        let mut ordered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // Три круга: живой держатель, живой сосед, всё остальное из истории.
        let rest = self
            .ctx
            .store
            .members(space)
            .map(|rows| rows.into_iter().map(|r| r.id).collect::<Vec<_>>())
            .unwrap_or_default();

        for who in holders
            .iter()
            .filter(|id| online.contains(id))
            .chain(online.iter().filter(|id| !holders.contains(id)))
            .chain(holders.iter())
            .chain(rest.iter())
        {
            if *who != me && seen.insert(*who) {
                ordered.push(*who);
            }
        }
        ordered
    }

    /// Скачать вложение. Возвращает путь к готовому файлу.
    ///
    /// Держателей спрашиваем волнами, а не по одному: в волне все наперегонки,
    /// и качаем у того, кто первым ответил «есть». Раньше живой держатель стоял
    /// в очереди за мёртвыми, и каждый мёртвый стоил шести секунд. Сначала те,
    /// кто сейчас на связи, — у них ответ придёт за секунды.
    ///
    /// Оборванная загрузка продолжается с того же места, уже у победителя
    /// следующей волны: байты одни и те же, хеш один.
    ///
    /// `live_only` — не звать тех, кого нет в сети. Так ходит фоновая подкачка:
    /// она повторяет попытки часто, и стучаться каждый раз ко всем ушедшим
    /// значило бы забивать сеть дозвонами в пустоту.
    pub async fn fetch_blob(
        &self,
        space: SpaceId,
        hash: crate::domain::Id,
        _size: u64,
        holders: &[crate::domain::Id],
        live_only: bool,
    ) -> Result<std::path::PathBuf> {
        // Один файл — одна загрузка. Интерфейс и фоновая подкачка просят его
        // одновременно, и вдвоём они писали бы в один и тот же `.part`.
        let lock = self
            .blob_locks
            .lock()
            .entry(hash)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;
        let result = self
            .fetch_blob_locked(space, hash, holders, live_only)
            .await;
        drop(_guard);
        // Замок больше никому не нужен — иначе таблица росла бы на каждый файл.
        let mut locks = self.blob_locks.lock();
        if locks.get(&hash).is_some_and(|l| Arc::strong_count(l) <= 2) {
            locks.remove(&hash);
        }
        result
    }

    async fn fetch_blob_locked(
        &self,
        space: SpaceId,
        hash: crate::domain::Id,
        holders: &[crate::domain::Id],
        live_only: bool,
    ) -> Result<std::path::PathBuf> {
        if let Some(path) = self.ctx.store.blob_path(hash)?.filter(|p| p.exists()) {
            return Ok(path); // пока ждали замка, файл докачал кто-то другой
        }
        let key = self
            .ctx
            .space(space)
            .ok_or_else(|| anyhow::anyhow!("неизвестное пространство"))?
            .key;
        let target = self.ctx.blob_path(hash);
        let partial = target.with_extension("part");
        let me = self.endpoint.id();

        let online: std::collections::HashSet<_> = self
            .ctx
            .presence_of(space)
            .into_iter()
            .map(|p| p.author)
            .collect();
        let (live, rest): (Vec<_>, Vec<_>) = self
            .candidates(space, holders)
            .into_iter()
            .filter_map(|id| {
                iroh::PublicKey::from_bytes(&id.0)
                    .ok()
                    .map(|peer| (id, peer))
            })
            .filter(|(_, peer)| *peer != me)
            .partition(|(id, _)| online.contains(id));
        let mut waves: Vec<Vec<EndpointId>> = live
            .chunks(BLOB_WAVE)
            .map(|w| w.iter().map(|(_, p)| *p).collect())
            .collect();
        if !live_only {
            waves.extend(
                rest.chunks(BLOB_WAVE)
                    .map(|w| w.iter().map(|(_, p)| *p).collect()),
            );
        }
        if waves.is_empty() {
            return Err(anyhow::anyhow!(
                "некого спросить: никого с этим файлом нет в сети"
            ));
        }

        let mut last: Option<anyhow::Error> = None;
        let mut resumed = 0;
        let mut wave_index = 0;
        while wave_index < waves.len() {
            let offset = tokio::fs::metadata(&partial)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            let Some(offer) = self
                .race(&waves[wave_index], space, hash, key, offset, &mut last)
                .await
            else {
                wave_index += 1;
                continue;
            };
            match blobs::receive(&self.ctx, offer, hash, &target, &partial, offset).await {
                Ok(path) => return Ok(path),
                Err(err) => {
                    tracing::debug!(hash = %hash.short(), %err, "загрузка оборвалась, продолжим");
                    last = Some(err);
                    // Оборвалось посреди — та же волна ещё раз, с нового места:
                    // держатель, скорее всего, жив, а байты уже на диске.
                    resumed += 1;
                    if resumed > BLOB_RESUMES {
                        break;
                    }
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("ни у кого из спрошенных файла нет")))
    }

    /// Спросить волну держателей разом; первый ответивший «есть» — победитель.
    /// Остальные запросы гасятся вместе с задачами: отменённый поток держатель
    /// видит сразу и перестаёт слать.
    async fn race(
        &self,
        wave: &[EndpointId],
        space: SpaceId,
        hash: crate::domain::Id,
        key: [u8; 32],
        offset: u64,
        last: &mut Option<anyhow::Error>,
    ) -> Option<blobs::Offer> {
        let mut asks = tokio::task::JoinSet::new();
        for peer in wave {
            let client = self.blob_client.clone();
            let endpoint = self.endpoint.clone();
            let peer = *peer;
            asks.spawn(async move { client.ask(&endpoint, peer, space, hash, &key, offset).await });
        }
        while let Some(joined) = asks.join_next().await {
            match joined {
                Ok(Ok(offer)) => {
                    asks.abort_all();
                    return Some(offer);
                }
                Ok(Err(err)) => *last = Some(err),
                Err(_) => {}
            }
        }
        None
    }

    /// Тянуть файлы самим, не дожидаясь, пока их покажут.
    ///
    /// Раньше файл просил только интерфейс — и только когда человек открывал
    /// ленту. Автор к тому времени часто уже уходил, и картинка не приходила
    /// никогда. Теперь всё, что не больше [`EAGER_BLOB`], расходится по всем,
    /// пока автор на связи, и дальше его отдаёт любой, у кого файл есть.
    fn keep_blobs_fetched(self: Arc<Self>) {
        tokio::spawn(async move {
            let slots = Arc::new(tokio::sync::Semaphore::new(BLOB_PARALLEL));
            loop {
                tokio::select! {
                    _ = self.endpoint.closed() => return,
                    _ = self.ctx.blobs_wanted.notified() => {}
                    _ = tokio::time::sleep(BLOB_SWEEP) => {}
                }
                // Новые события приходят пачкой — даём пачке долететь.
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;

                let since = crate::domain::now_ms() - EAGER_WINDOW_MS;
                let missing = self
                    .ctx
                    .store
                    .missing_blobs(EAGER_BLOB, since, 64)
                    .unwrap_or_default();
                for (space, hash, size) in missing {
                    if !self.blob_due(hash) {
                        continue;
                    }
                    let Ok(permit) = slots.clone().acquire_owned().await else {
                        return;
                    };
                    let net = self.clone();
                    tokio::spawn(async move {
                        let holders = net.ctx.store.attachment_holders(hash).unwrap_or_default();
                        match net.fetch_blob(space, hash, size, &holders, true).await {
                            Ok(_) => {
                                net.blob_retry.lock().remove(&hash);
                                let _ =
                                    net.ctx.notices.send(Notice::Applied { space, event: hash });
                            }
                            Err(err) => {
                                tracing::debug!(hash = %hash.short(), %err, "файл пока не достать");
                                net.blob_failed(hash);
                            }
                        }
                        drop(permit);
                    });
                }
            }
        });
    }

    /// Пора ли снова пробовать этот файл. Заодно отмечает его занятым.
    fn blob_due(&self, hash: crate::domain::Id) -> bool {
        let mut retry = self.blob_retry.lock();
        let entry = retry
            .entry(hash)
            .or_insert((0, std::time::Instant::now(), false));
        if entry.2 || entry.1 > std::time::Instant::now() {
            return false;
        }
        entry.2 = true;
        true
    }

    /// Не вышло — следующая попытка позже, и чем дольше не выходит, тем реже.
    fn blob_failed(&self, hash: crate::domain::Id) {
        let mut retry = self.blob_retry.lock();
        let entry = retry
            .entry(hash)
            .or_insert((0, std::time::Instant::now(), false));
        let pause = BLOB_BACKOFF[(entry.0 as usize).min(BLOB_BACKOFF.len() - 1)];
        *entry = (entry.0 + 1, std::time::Instant::now() + pause, false);
    }

    /// Догнать историю у соседа, переиспользуя уже поднятое соединение.
    fn catch_up(self: Arc<Self>, space: SpaceId, peer: EndpointId) {
        // Сверка к одному соседу заводится из трёх мест сразу: по его появлению,
        // по часам и по маячку локальной сети. Пускаем одну — остальные две
        // спрашивали бы ровно то же самое и ровно у того же человека.
        if !self.syncing.lock().insert((space, peer)) {
            return;
        }
        tokio::spawn(async move {
            match self.sync_once(space, peer).await {
                Ok(0) => tracing::debug!(space = %space.short(), "история уже совпадала"),
                Ok(n) => tracing::info!(space = %space.short(), events = n, "догнали историю"),
                Err(err) => tracing::debug!(%err, "досинхронизация не удалась"),
            }
            self.syncing.lock().remove(&(space, peer));
        });
    }

    /// Один обмен историей: сперва по живому соединению, и только если его нет
    /// или оно отвалилось — новым.
    ///
    /// Спрашивать соединение о живости отдельно не пробуем: между ответом и
    /// использованием оно всё равно может умереть, так что проверять пришлось бы
    /// дважды. Дешевле сразу воспользоваться, а на ошибке выбросить из пула и
    /// один раз перенабрать.
    async fn sync_once(&self, space: SpaceId, peer: EndpointId) -> Result<usize> {
        let pooled = self.sync_pool.lock().get(&peer).cloned();
        if let Some(connection) = pooled {
            match sync::sync_over(&self.ctx, &connection, space).await {
                Ok(count) => return Ok(count),
                Err(err) => {
                    tracing::debug!(peer = %peer.fmt_short(), %err, "соединение сверки отвалилось");
                    self.sync_pool.lock().remove(&peer);
                }
            }
        }

        // Срок на дозвон обязателен: без него попытка до ушедшего соседа висела
        // до таймаута самого QUIC, а замок `syncing` всё это время не пускал к
        // нему следующую сверку — даже когда сосед уже вернулся.
        let connection = tokio::time::timeout(
            CONNECT_TIMEOUT,
            self.endpoint
                .connect(EndpointAddr::from(peer), sync::SYNC_ALPN),
        )
        .await
        .map_err(|_| anyhow::anyhow!("сосед не ответил вовремя"))??;
        self.sync_pool.lock().insert(peer, connection.clone());

        match sync::sync_over(&self.ctx, &connection, space).await {
            Ok(count) => Ok(count),
            Err(err) => {
                self.sync_pool.lock().remove(&peer);
                Err(err)
            }
        }
    }

    /// Периодически сообщаем соседям, что мы здесь.
    fn heartbeat(self: Arc<Self>, space: Space, generation: u64) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PRESENCE_INTERVAL);
            loop {
                ticker.tick().await;
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                if !self.is_current(space.id, generation)
                    || !self.senders.read().contains_key(&space.id)
                {
                    break;
                }
                let presence = self.presence_for(space.id);
                let _ = self.publish(space.id, &Broadcast::Presence(presence)).await;
            }
        });
    }

    /// Периодически выбрасываем присутствие тех, кто пропал без прощания.
    fn sweep_presence(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
            loop {
                ticker.tick().await;
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                for space in self.ctx.sweep_presence() {
                    let _ = self.ctx.notices.send(Notice::Presence { space });
                }
                // Плеер протухает втрое быстрее присутствия, но убираем его тем
                // же тиком: отдельный таймер ради этого не нужен.
                for space in self.ctx.sweep_players() {
                    let _ = self.ctx.notices.send(Notice::Player { space });
                }
            }
        });
    }

    /// Держим сериализованный собственный адрес актуальным — он нужен и
    /// маячку, и ссылке-приглашению.
    fn watch_own_addr(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3));
            let mut network = network_fingerprint(&self.endpoint.addr());
            let mut reacted: Option<std::time::Instant> = None;
            let mut pending = false;
            loop {
                ticker.tick().await;
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                let addr = self.endpoint.addr();
                if let Ok(raw) = postcard::to_stdvec(&addr) {
                    // Сам адрес обновляем всегда: он нужен ссылке-приглашению и
                    // маячку, и устаревший порт в нём хуже свежего.
                    if *self.addr_bytes.read() != raw {
                        *self.addr_bytes.write() = raw;
                        let _ = self.ctx.notices.send(Notice::Net);
                    }
                }

                // А сменой сети считаем только то, что ею и является: другой
                // ретранслятор или другой набор адресов. Прыгающий порт за
                // NAT провайдера — это не новая сеть, а обычный вторник.
                let now = network_fingerprint(&addr);
                if now != network {
                    network = now;
                    pending = true;
                }
                let cooled = reacted.is_none_or(|at| at.elapsed() >= NETWORK_CHANGE_COOLDOWN);
                if pending && cooled {
                    pending = false;
                    reacted = Some(std::time::Instant::now());
                    // Ноутбук проснулся, переехали на другой Wi-Fi, поднялся
                    // или упал туннель — ждать очередного круга опроса нельзя.
                    self.clone().after_network_change();
                }
            }
        });
    }

    /// Сеть под ногами поменялась: зовём соседей и сверяем историю.
    ///
    /// Соединения досинхронизации больше не рвём: iroh переносит их на новый
    /// путь сам, а умершее выбросит первая же неудачная сверка. Раньше пул
    /// очищался целиком — и при ложной тревоге каждый раз заново поднималось
    /// по соединению на соседа.
    fn after_network_change(self: Arc<Self>) {
        tokio::spawn(async move {
            if self.stopping.load(Ordering::Acquire) {
                return;
            }
            tracing::info!("сменилась сеть — зовём соседей заново");
            self.rejoin_lonely_spaces().await;
            // Смена сети — событие редкое (раз в полминуты от силы), и здесь
            // спрашиваем всех знакомых, а не только недавно виденных: после
            // сна ноутбука «недавно» не был никто.
            for space in self.ctx.space_list() {
                for peer in self.known_ids(space.id) {
                    self.clone().catch_up(space.id, peer);
                }
            }
            let _ = self.ctx.notices.send(Notice::Net);
        });
    }

    /// Держим рой живым: если в пространстве не осталось соседей — зовём заново.
    ///
    /// Сам рой этого не сделает. Он восстанавливает связи из пассивного набора
    /// известных участников, а когда тот пуст — а он пуст после запуска, после
    /// сна ноутбука и после смены сети — восстанавливать не из чего, и узел
    /// остаётся отрезанным навсегда, показывая пустое пространство и пустой
    /// звонок. Поэтому исходный дозвон повторяем мы сами.
    fn keep_swarm_alive(self: Arc<Self>) {
        tokio::spawn(async move {
            // Небольшая фора подписке при запуске: она идёт параллельно и обычно
            // успевает за миллисекунды. Если всё же не успеет, повторный вход
            // просто заменит отправителя, а дубли событий отсеет `apply`.
            tokio::time::sleep(REJOIN_MIN).await;

            let mut retry = REJOIN_MIN;
            while !self.stopping.load(Ordering::Acquire) {
                let wait = if self.rejoin_lonely_spaces().await {
                    let now = retry;
                    retry = (retry * 2).min(REJOIN_MAX);
                    now
                } else {
                    // Рой на месте: проверяем редко. Но счётчик сбрасываем, чтобы
                    // следующая беда снова начиналась с быстрых попыток, а не с
                    // двадцати секунд молчания.
                    retry = REJOIN_MIN;
                    REJOIN_MAX
                };
                tokio::time::sleep(wait).await;
            }
        });
    }

    /// Позвать соседей туда, где мы остались одни.
    /// Возвращает `true`, если хоть в одном пространстве мы одни.
    async fn rejoin_lonely_spaces(self: &Arc<Self>) -> bool {
        // Раньше здесь стояло «не видно нас самих — не зовём никого». Но
        // «видно» означает ретранслятор или внешний адрес, а в локальной сети
        // без интернета не будет ни того, ни другого никогда. Получалось, что
        // именно там, где сосед сидит за соседним столом и его адрес у нас уже
        // записан, повторный зов не случался ни разу.
        let mut lonely = false;
        for space in self.ctx.space_list() {
            if self.stopping.load(Ordering::Acquire) {
                return false;
            }
            let Some(sender) = self.senders.read().get(&space.id).cloned() else {
                lonely = true;
                // Подписки ещё нет — значит вход при запуске не удался.
                if let Err(err) = self.join(space.clone()).await {
                    tracing::debug!(space = %space.id.short(), %err, "повторный вход не удался");
                }
                continue;
            };
            let neighbors = self
                .neighbors
                .read()
                .get(&space.id)
                .cloned()
                .unwrap_or_default();
            let in_call = self.media.active().map(|(id, _)| id) == Some(space.id);
            let peers = if neighbors.is_empty() {
                lonely = true;
                self.known_ids(space.id)
            } else if in_call {
                // При частичном обрыве NeighborDown уже удалил presence.
                // Восстанавливаем gossip, чтобы заново узнать состав звонка.
                missing_peers(self.reachable_ids(space.id), &neighbors)
            } else {
                continue;
            };
            if peers.is_empty() {
                continue;
            }
            tracing::debug!(space = %space.id.short(), count = peers.len(), "зовём соседей заново");
            if let Err(err) = sender.join_peers(peers).await {
                tracing::debug!(%err, "повторный зов не прошёл");
            }
        }
        lonely
    }

    /// Сверять историю с соседями по часам, а не по случаю.
    ///
    /// Событие уходит в рой ровно один раз. Присутствие и «печатает» ходят по
    /// кругу каждые десять секунд, поэтому потерянный удар сердца сам собой
    /// заменяется следующим, а потерянное сообщение не заменяется ничем. Отсюда
    /// и жалоба, которая звучит невозможно: «в сети» видно, «печатает» видно, а
    /// сообщений нет.
    ///
    /// Второй шанс у события был только один — сверка при появлении нового
    /// соседа. Но пока соседи на месте, никто не появляется, и сверять историю
    /// оказывается некому. В локальной сети это лечил маячок: он зовёт сверку
    /// каждые пять секунд, и потерянное подбиралось само. Через интернет
    /// маячка нет — и ровно поэтому «на одном вайфае работает, на разных нет».
    fn keep_history_in_sync(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SYNC_INTERVAL);
            let mut rounds: u32 = 0;
            ticker.tick().await; // первый тик приходит сразу, он не нужен
            loop {
                ticker.tick().await;
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                rounds = rounds.wrapping_add(1);
                // Раз в полминуты спрашиваем всех, кого знаем, а не только
                // соседей по рою. Это и есть почтальон: событие, которое не
                // дошло до человека напрямую, доезжает через любого, кто
                // сейчас в сети и уже его получил.
                let postman = rounds.is_multiple_of(POSTMAN_EVERY);

                for space in self.ctx.space_list() {
                    let mut peers: Vec<_> = self
                        .neighbors
                        .read()
                        .get(&space.id)
                        .map(|set| set.iter().copied().collect())
                        .unwrap_or_default();
                    if postman {
                        for peer in self.reachable_ids(space.id) {
                            if !peers.contains(&peer) {
                                peers.push(peer);
                            }
                        }
                    }
                    // Список соседей ведёт рой, и на нём же он спотыкается:
                    // после переподписки или короткого обрыва набор пустеет,
                    // хотя связь с людьми никуда не делась. Сверять в такую
                    // минуту оказывается не с кем — ровно тогда, когда это
                    // нужнее всего. Поэтому если рой молчит, спрашиваем тех, с
                    // кем уже разговаривали: они и есть участники пространства.
                    if peers.is_empty() {
                        peers = self.reachable_ids(space.id);
                    }
                    // Никого и среди недавних — значит, мы сами долго были
                    // офлайн, и «недавно» не был никто. Тогда раз в круг
                    // почтальона стучимся ко всем знакомым: дорого, но редко.
                    if peers.is_empty() && postman {
                        peers = self.known_ids(space.id);
                    }
                    // Сверка дешёвая: расходятся версии — приезжают только
                    // недостающие события, совпадают — один короткий раунд.
                    for peer in peers {
                        self.clone().catch_up(space.id, peer);
                    }
                }
            }
        });
    }

    /// Идентификаторы соседей, с которыми уже общались.
    fn known_ids(&self, space: SpaceId) -> Vec<EndpointId> {
        self.ctx
            .store
            .known_peers(space)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(peer, addr)| {
                // Сохранённый адрес — запасной путь, если публичный справочник
                // в этой сети недоступен.
                if let Some(raw) = addr {
                    if let Ok(known) = postcard::from_bytes::<EndpointAddr>(&raw) {
                        if known.id != self.endpoint.id() {
                            self.lookup.add_endpoint_info(known);
                        }
                    }
                }
                EndpointId::from_bytes(&peer.0)
                    .ok()
                    .filter(|id| *id != self.endpoint.id())
            })
            .collect()
    }

    /// Те, до кого есть смысл дозваниваться прямо сейчас: кто на связи по
    /// присутствию или был в сети последние минуты.
    ///
    /// Адреса из базы при этом всё равно кладутся в справочник — через
    /// `known_ids`, — чтобы дозвон не зависел от внешних служб имён.
    fn reachable_ids(&self, space: SpaceId) -> Vec<EndpointId> {
        let known = self.known_ids(space);
        let mut recent: std::collections::HashSet<crate::domain::Id> = self
            .ctx
            .store
            .recent_peers(space, now_ms() - POSTMAN_RECENT_MS)
            .unwrap_or_default()
            .into_iter()
            .collect();
        recent.extend(self.ctx.presence_of(space).into_iter().map(|p| p.author));
        known
            .into_iter()
            .filter(|id| recent.contains(&crate::domain::Id(*id.as_bytes())))
            .collect()
    }

    /// Локальная сеть: слушаем маячки и подключаемся к найденным.
    fn serve_lan(self: Arc<Self>) {
        let mut found = lan::spawn(self.ctx.clone(), self.addr_bytes.clone());
        tokio::spawn(async move {
            while let Some((addr_bytes, spaces)) = found.recv().await {
                let Ok(addr) = postcard::from_bytes::<EndpointAddr>(&addr_bytes) else {
                    continue;
                };
                if addr.id == self.endpoint.id() {
                    continue; // собственный маячок вернулся по петле
                }
                // Кладём адрес в справочник, чтобы gossip мог до него дозвониться.
                self.lookup.add_endpoint_info(addr.clone());

                // Маячок кричит раз в две секунды, а сосед, как правило, уже на
                // связи. Звать его в рой и сверять историю на каждый крик —
                // лишняя работа на том же узле, по которому идёт звонок.
                let due = {
                    let mut seen = self.lan_synced.lock();
                    let due = seen
                        .get(&addr.id)
                        .is_none_or(|at| at.elapsed() >= LAN_SYNC_EVERY);
                    if due {
                        seen.insert(addr.id, std::time::Instant::now());
                    }
                    due
                };
                for space in spaces {
                    let neighbour = self
                        .neighbors
                        .read()
                        .get(&space)
                        .is_some_and(|set| set.contains(&addr.id));
                    if neighbour && !due {
                        continue;
                    }
                    // Клонируем отправителя и сразу отпускаем блокировку:
                    // держать её через .await нельзя — future перестаёт быть Send.
                    let sender = self.senders.read().get(&space).cloned();
                    if let (Some(sender), false) = (sender, neighbour) {
                        let _ = sender.join_peers(vec![addr.id]).await;
                    }
                    // Сверка — по тому же расписанию и для тех, кто ещё не
                    // сосед по рою: позвать его в рой дёшево, гонять историю
                    // на каждый крик маячка — нет.
                    if due {
                        self.clone().catch_up(space, addr.id);
                    }
                }
            }
        });
    }
}

/// Чем сеть отличается от другой сети: ретранслятор и собственные адреса
/// интерфейсов.
///
/// Внешний адрес сюда не входит намеренно. За NAT провайдера его порт меняется
/// от проверки к проверке, а у части провайдеров — и сам адрес, из общего
/// пула, и раньше каждый такой прыжок выглядел сменой сети. Настоящая смена —
/// другой Wi-Fi, поднятый туннель — меняет адреса самих интерфейсов.
fn network_fingerprint(addr: &EndpointAddr) -> Vec<String> {
    let mut parts: Vec<String> = addr
        .addrs
        .iter()
        .filter_map(|addr| match addr {
            iroh::TransportAddr::Relay(url) => Some(format!("relay {url}")),
            iroh::TransportAddr::Ip(socket) if is_local(&socket.ip()) => {
                Some(format!("ip {}", socket.ip()))
            }
            _ => None,
        })
        .collect();
    parts.sort();
    parts.dedup();
    parts
}

/// Адрес из домашней сети, по которому нас не найти из другого города.
fn is_local(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

impl Net {
    /// Ретранслятор, через который нас можно найти. Пусто — значит ни один не
    /// подключился: в такой сети связь возможна только внутри своего Wi-Fi.
    pub fn relay_now(&self) -> Option<String> {
        self.endpoint
            .addr()
            .addrs
            .iter()
            .find_map(|addr| match addr {
                iroh::TransportAddr::Relay(url) => Some(url.to_string()),
                _ => None,
            })
    }

    /// Внешний адрес, каким нас видит интернет.
    pub fn external_now(&self) -> Option<String> {
        self.endpoint
            .addr()
            .addrs
            .iter()
            .find_map(|addr| match addr {
                iroh::TransportAddr::Ip(socket) if !is_local(&socket.ip()) => {
                    Some(socket.to_string())
                }
                _ => None,
            })
    }

    /// Сколько живых соседей во всех пространствах вместе.
    pub fn neighbor_count(&self) -> usize {
        self.neighbors.read().values().map(|set| set.len()).sum()
    }
}

fn retire_generation(all: &mut HashMap<SpaceId, u64>, space: SpaceId, ended: u64) -> bool {
    match all.get_mut(&space) {
        Some(current) if *current == ended => {
            *current += 1;
            true
        }
        _ => false,
    }
}

fn missing_peers(
    recent: Vec<EndpointId>,
    neighbors: &std::collections::HashSet<EndpointId>,
) -> Vec<EndpointId> {
    recent
        .into_iter()
        .filter(|id| !neighbors.contains(id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_counts_each_failed_dial_once() {
        use RelayPhase::*;
        let mut previous = None;
        let states = [Dialing, Failed, Failed, Dialing, Failed, Dialing, Failed];
        let failures = states.map(|phase| phase.failure_after(previous.replace(phase)));
        assert_eq!(failures, [false, true, false, false, true, false, true]);
        assert!(Dialing.failure_after(Some(Online)));
        assert!(Failed.failure_after(Some(Online)));
        assert!(!Online.failure_after(Some(Failed)));
    }

    #[test]
    fn ended_stream_cannot_retire_replacement() {
        let space = crate::domain::Id([3; 32]);
        let mut generations = HashMap::from([(space, 2)]);
        assert!(!retire_generation(&mut generations, space, 1));
        assert!(retire_generation(&mut generations, space, 2));
        assert!(!retire_generation(&mut generations, space, 2));
    }

    #[test]
    fn partial_disconnect_retries_only_missing_neighbor() {
        let live = addr(&[]).id;
        let lost = iroh::SecretKey::from_bytes(&[8; 32]).public();
        assert_eq!(missing_peers(vec![live, lost], &[live].into()), vec![lost]);
    }

    fn addr(ips: &[&str]) -> EndpointAddr {
        let id = iroh::SecretKey::from_bytes(&[7u8; 32]).public();
        let mut addr = EndpointAddr::new(id)
            .with_relay_url("https://euc1-1.relay.n0.iroh.link./".parse().unwrap());
        for ip in ips {
            addr = addr.with_ip_addr(ip.parse().unwrap());
        }
        addr
    }

    #[test]
    fn hopping_external_port_is_not_a_new_network() {
        // За NAT провайдера внешний порт меняется от проверки к проверке, а у
        // части провайдеров — и сам адрес. Сменой сети это не считается.
        let before = addr(&["192.168.1.5:50000", "95.24.1.1:41000"]);
        let after = addr(&["192.168.1.5:50000", "95.24.7.9:52311"]);
        assert_eq!(network_fingerprint(&before), network_fingerprint(&after));
    }

    #[test]
    fn other_wifi_is_a_new_network() {
        let home = addr(&["192.168.1.5:50000"]);
        let cafe = addr(&["10.0.0.17:50000"]);
        assert_ne!(network_fingerprint(&home), network_fingerprint(&cafe));
    }
}
