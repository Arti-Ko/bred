//! Голосовые и видеозвонки.
//!
//! Комната — это голосовой канал: кто выставил `presence.voice`, тот в звонке.
//! Отдельного сигнального сервера нет и не нужно — присутствие и так разлетается
//! по gossip, а адреса умеет находить iroh.
//!
//! Топология — полная сетка (mesh): каждый шлёт свой поток каждому. Кадр при
//! этом кодируется и шифруется **один раз**, а рассылается готовыми байтами,
//! поэтому процессор от числа собеседников не зависит — растёт только исходящий
//! канал. Именно он и есть предел сетки, и держит его governor битрейта ниже.
//!
//! Транспорт звука — QUIC-датаграммы: для реального времени потерять кадр лучше,
//! чем ждать его ретрансмита и уронить весь звук. Картинка идёт надёжными
//! потоками, но у камеры и у экрана они **разные**: иначе ключевой кадр
//! демонстрации на двести килобайт вставал поперёк дороги всему видео.

use anyhow::{anyhow, Result};
use bytes::Bytes;
use chacha20poly1305::{
    aead::{AeadInPlace, KeyInit},
    ChaCha20Poly1305, Nonce, Tag,
};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr, EndpointId,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Sender;

use super::quality::{self, LinkBook, LinkReport, LinkStat, Sample};
use super::{
    ctx::{Ctx, Notice},
    wire::Presence,
};
use crate::domain::{ChannelId, Id, SpaceId};

/// Версия поднята вместе с форматом кадра.
///
/// Старый и новый БРЕД не должны договориться о медиа: разойдись они по формату
/// заголовка — и звонок выглядел бы установленным, но состоял бы из тишины и
/// чёрных прямоугольников. Разные ALPN честнее: связь просто не поднимется.
pub const MEDIA_ALPN: &[u8] = b"bred/media/3";

/// Как часто сверяем состав комнаты с присутствием.
const RECONCILE: Duration = Duration::from_secs(1);
/// Через сколько дозванивается и вторая сторона.
///
/// Обычно соединение поднимает тот, чей идентификатор меньше — иначе получили бы
/// две встречные. Но если у него дозвон не проходит (бывает при недружелюбном
/// NAT ровно с одной стороны), ждать его вечно нельзя: связи не будет вообще.
/// Поэтому через несколько секунд право набирать получает и вторая сторона.
const DIAL_FALLBACK: Duration = Duration::from_secs(3);
/// Сколько ждём, пока собеседник возьмёт трубку.
///
/// Без срока недозвон висел до таймаута самого QUIC, а сверка тем временем
/// каждую секунду заводила следующий: к одному человеку шло по пять попыток
/// сразу, и они вытесняли друг друга по мере того, как доходили.
const DIAL_TIMEOUT: Duration = Duration::from_secs(8);
/// Как часто напоминаем собеседнику по медиа-соединению, что мы на связи.
///
/// Звук идёт непрерывно, но не всегда: микрофон может не отдать ни кадра, а
/// старый собеседник — молчать по своим причинам. Отметка раз в секунду стоит
/// сорок пять байт и отличает «молчит» от «пропал».
const PING_EVERY: Duration = Duration::from_secs(1);
/// Сколько тишины терпим от соединения, прежде чем считать его мёртвым.
///
/// Это и есть «протухшая комната». Собеседник перезапустил приложение, уснул
/// вместе с ноутбуком или сменил сеть — а у нас в таблице оставалось его
/// прежнее соединение. Пока оно там, набирать его заново было некому: сверка
/// видела «уже на связи» и шла дальше, а QUIC узнаёт о смерти пути только по
/// своему таймауту. Пришедший в комнату через полчаса попадал ровно сюда.
const SILENT_AFTER: Duration = Duration::from_secs(6);
/// Сколько тишины достаточно, чтобы новое соединение вытеснило старое,
/// даже если старое «правильного» направления.
const QUIET_FOR_REPLACE: Duration = Duration::from_secs(2);
/// Сколько кадров держим в сборке, прежде чем признать их потерянными.
const REASSEMBLY_WINDOW: usize = 24;
/// Запас на служебные поля и шифрование внутри датаграммы.
const OVERHEAD: usize = 64;
/// Консервативный потолок датаграммы, если транспорт не сообщил свой.
const SAFE_DATAGRAM: usize = 1200;
/// Сколько кадров картинки ждут отправки каждому собеседнику. Очередь короткая:
/// если не успеваем, честнее выбросить кадр, чем копить задержку.
const VIDEO_QUEUE: usize = 6;
/// Потолок на кадр, пришедший потоком: защита от пира, который пришлёт гигабайт.
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Сколько кадров ждут интерфейс. Очередь намеренно короткая: в реальном
/// времени опоздавший кадр не нужен никому, а неограниченная очередь при
/// медленном получателе съедает память гигабайтами.
pub const SINK_QUEUE: usize = 96;
/// Не чаще одного ключевого кадра по просьбе в это время.
///
/// Ключевой кадр экрана весит сотни килобайт. Просят его как раз тогда, когда
/// канал не справляется, и ответ на каждую просьбу без паузы добивал бы канал
/// окончательно.
const KEYFRAME_COOLDOWN: Duration = Duration::from_millis(700);
/// Метка в пинге: «пришли ключевой кадр». Дальше — дорожка и кому.
///
/// Едет в пинге, а не новой дорожкой: старые версии пинг узнают и отбрасывают,
/// не заглядывая внутрь, — формат и ALPN менять не пришлось.
const PING_WANT_KEYFRAME: u8 = 1;

// ── формат провода ──────────────────────────────────────────────────────────

/// Заголовок кадра на проводе.
///
/// Раньше здесь ехал `postcard` со структурой, в которой лежали три полных
/// 32-байтных идентификатора: пространство, канал и автор. Сто двенадцать байт
/// служебного плюс двадцать четыре байта случайного nonce — на восемьдесят
/// байт голоса. Опус на 32 кбит/с занимал в эфире девяносто три.
///
/// Ни одно из трёх полей не нужно. Соединение уже привязано к паре пиров и к
/// своему ALPN, комната известна из `call`, а автор — из `remote_id()`, где его
/// подтвердил QUIC. Раньше автор брался из тела пакета, и любой участник
/// пространства мог представиться кем угодно; теперь подделать его нельзя.
///
/// `[0]` дорожка (биты 0-2), кодек (биты 3-5) и признак ключевого кадра
/// (бит 7), `[1..5]` метка канала, `[5..9]` номер кадра, `[9..11]` номер части,
/// `[11..13]` всего частей, `[13..21]` время в микросекундах.
const HEADER: usize = 21;
/// Дорожек всего четыре, и больше восьми не будет: под них хватает трёх бит.
const TRACK_MASK: u8 = 0x07;
/// Кодек живёт в соседних трёх битах того же байта — лишний байт на кадр при
/// полусотне кадров в секунду на каждого собеседника не стоит своей ясности.
const CODEC_SHIFT: u8 = 3;
const CODEC_MASK: u8 = 0x07;

/// Счётчик nonce на проводе.
const NONCE_WIRE: usize = 8;
/// Тег Poly1305.
const TAG: usize = 16;
/// Столько служебного приходится на каждую датаграмму: было 152, стало 45.
pub const WIRE_OVERHEAD: usize = NONCE_WIRE + HEADER + TAG;

/// Разобранный заголовок.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Head {
    track: Track,
    keyframe: bool,
    /// Каким кодеком сжат кадр. Ядро в него не заглядывает и не перекодирует —
    /// только доносит до чужого вебвью, которому иначе нечем настроить декодер.
    ///
    /// Кодек выбирает отправитель, и на разных машинах он разный: где есть
    /// аппаратный H.264, картинка идёт им, а VP8 остаётся для тех, у кого нет
    /// ничего лучше. Раньше кодек был прибит гвоздями с обеих сторон, и любая
    /// попытка взять кодек получше кончалась чёрным прямоугольником.
    codec: u8,
    channel_tag: [u8; 4],
    seq: u32,
    part: u16,
    parts: u16,
    ts: i64,
}

impl Head {
    fn write(&self, out: &mut Vec<u8>) {
        out.push(
            self.track.code()
                | ((self.codec & CODEC_MASK) << CODEC_SHIFT)
                | if self.keyframe { 0x80 } else { 0 },
        );
        out.extend_from_slice(&self.channel_tag);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.part.to_le_bytes());
        out.extend_from_slice(&self.parts.to_le_bytes());
        out.extend_from_slice(&self.ts.to_le_bytes());
    }

    fn read(raw: &[u8]) -> Option<Self> {
        if raw.len() < HEADER {
            return None;
        }
        Some(Self {
            track: Track::from_code(raw[0] & TRACK_MASK)?,
            keyframe: raw[0] & 0x80 != 0,
            codec: (raw[0] >> CODEC_SHIFT) & CODEC_MASK,
            channel_tag: raw[1..5].try_into().ok()?,
            seq: u32::from_le_bytes(raw[5..9].try_into().ok()?),
            part: u16::from_le_bytes(raw[9..11].try_into().ok()?),
            parts: u16::from_le_bytes(raw[11..13].try_into().ok()?),
            ts: i64::from_le_bytes(raw[13..21].try_into().ok()?),
        })
    }
}

/// Метка канала: четырёх байт хватает, чтобы отбросить кадр из прошлой комнаты,
/// и не хватает, чтобы по ней что-то узнать снаружи — она и так под шифром.
fn channel_tag(channel: ChannelId) -> [u8; 4] {
    [channel.0[0], channel.0[1], channel.0[2], channel.0[3]]
}

/// Ключ дорожки одного отправителя.
///
/// Свой ключ на каждого отправителя нужен, чтобы nonce можно было считать
/// счётчиком, а не брать случайным. Общий ключ пространства плюс счётчик с нуля
/// у обеих сторон — это повтор пары (ключ, nonce), а для ChaCha20-Poly1305 повтор
/// nonce означает потерю всей защиты разом.
fn media_key(space_key: &[u8; 32], sender: Id) -> ChaCha20Poly1305 {
    let mut material = [0u8; 64];
    material[..32].copy_from_slice(space_key);
    material[32..].copy_from_slice(&sender.0);
    let derived = blake3::derive_key("bred media key v1", &material);
    ChaCha20Poly1305::new((&derived).into())
}

fn nonce_of(counter: u64) -> Nonce {
    let mut raw = [0u8; 12];
    raw[4..].copy_from_slice(&counter.to_le_bytes());
    *Nonce::from_slice(&raw)
}

/// Собрать датаграмму: счётчик открыто, заголовок и тело под шифром.
///
/// Одно выделение на кадр и ни одной лишней копии: раньше `seal()` строил
/// `postcard`-вектор, потом второй вектор под nonce, потом копировал в него
/// результат шифрования — три аллокации и два прохода по памяти на каждый из
/// полусотни пакетов в секунду.
fn seal_media(
    cipher: &ChaCha20Poly1305,
    counter: u64,
    head: &Head,
    data: &[u8],
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(WIRE_OVERHEAD + data.len());
    out.extend_from_slice(&counter.to_le_bytes());
    head.write(&mut out);
    out.extend_from_slice(data);

    let tag = cipher
        .encrypt_in_place_detached(&nonce_of(counter), &[], &mut out[NONCE_WIRE..])
        .map_err(|_| anyhow!("не удалось зашифровать кадр"))?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Разобрать датаграмму обратно. Возвращает заголовок и расшифрованное тело.
fn open_media(cipher: &ChaCha20Poly1305, raw: &[u8]) -> Option<(Head, Vec<u8>)> {
    if raw.len() < WIRE_OVERHEAD {
        return None;
    }
    let counter = u64::from_le_bytes(raw[..NONCE_WIRE].try_into().ok()?);
    let (body, tag) = raw[NONCE_WIRE..].split_at(raw.len() - NONCE_WIRE - TAG);

    let mut plain = body.to_vec();
    cipher
        .decrypt_in_place_detached(&nonce_of(counter), &[], &mut plain, Tag::from_slice(tag))
        .ok()?;

    let head = Head::read(&plain)?;
    plain.drain(..HEADER);
    Some((head, plain))
}

// ── дорожки ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Track {
    Audio,
    Video,
    /// Демонстрация экрана. Отдельно от камеры, чтобы показывать обе разом.
    Screen,
    /// Звук вместе с демонстрацией экрана.
    ScreenAudio,
    /// Общий плеер комнаты: звук приложения, который ведущий включил на всех.
    ///
    /// Отдельно от звука экрана, и не по формальности: у него своя громкость у
    /// каждого слушателя, свой битрейт и два канала вместо одного. Музыка в
    /// моно на тридцати двух килобитах — это уже не музыка.
    Music,
    /// «Я на связи» — пустой кадр раз в секунду, только для отметки живости.
    ///
    /// Старые версии такую дорожку не знают и молча отбрасывают кадр — им он и
    /// не нужен, они шлют звук непрерывно.
    Ping,
}

impl Track {
    /// Картинку нельзя терять: пропавший кусок кадра рассыпает весь кадр и
    /// тянется артефактами до следующего ключевого. Поэтому видео едет
    /// надёжными потоками, а звук — датаграммами, где потеря дешевле задержки.
    fn reliable(self) -> bool {
        matches!(self, Track::Video | Track::Screen)
    }

    /// Звук разбирает собственный движок ядра, а не вебвью.
    pub fn is_audio(self) -> bool {
        matches!(self, Track::Audio | Track::ScreenAudio | Track::Music)
    }

    fn code(self) -> u8 {
        match self {
            Track::Audio => 0,
            Track::Video => 1,
            Track::Screen => 2,
            Track::ScreenAudio => 3,
            Track::Music => 4,
            Track::Ping => 5,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Track::Audio),
            1 => Some(Track::Video),
            2 => Some(Track::Screen),
            3 => Some(Track::ScreenAudio),
            4 => Some(Track::Music),
            5 => Some(Track::Ping),
            _ => None,
        }
    }

    /// Имя для интерфейса — им governor называет дорожку, которой сменил битрейт.
    pub fn name(self) -> &'static str {
        match self {
            Track::Audio => "audio",
            Track::Video => "video",
            Track::Screen => "screen",
            Track::ScreenAudio => "screen-audio",
            Track::Music => "music",
            Track::Ping => "ping",
        }
    }
}

/// Звуковой кадр, пришедший от собеседника, — для движка звука в ядре.
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub author: Id,
    pub track: Track,
    pub seq: u32,
    /// У музыки — число каналов, у голоса не значит ничего.
    pub codec: u8,
    pub data: Vec<u8>,
}

/// Куда отдавать звук: движок звука живёт в своём модуле и про сеть не знает.
pub type AudioTap = Arc<dyn Fn(AudioPacket) + Send + Sync>;

/// Заголовок обмена с интерфейсом. Компактный бинарный формат: гонять кадры
/// видео через JSON было бы вчетверо дороже.
///
/// `[0]` версия, `[1]` дорожка, `[2]` флаги — ключевой кадр в бите 0 и кодек
/// в битах 1-3, `[3..35]` автор, `[35..43]` время, `[43..47]` номер кадра — по
/// нему вебвью видит потерю и растит буфер вместо того, чтобы булькать.
pub const UI_HEADER: usize = 47;
const UI_VERSION: u8 = 3;
/// Сдвиг кодека во флагах обмена с интерфейсом: бит 0 занят ключевым кадром.
const UI_CODEC_SHIFT: u8 = 1;

pub fn encode_for_ui(
    author: Id,
    track: Track,
    keyframe: bool,
    codec: u8,
    ts: i64,
    seq: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(UI_HEADER + data.len());
    out.push(UI_VERSION);
    out.push(track.code());
    out.push(u8::from(keyframe) | ((codec & CODEC_MASK) << UI_CODEC_SHIFT));
    out.extend_from_slice(&author.0);
    out.extend_from_slice(&ts.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Разбор того, что прислал интерфейс. Автор в заголовке игнорируется:
/// подставить чужой идентификатор из UI не должно быть возможно.
pub fn decode_from_ui(raw: &[u8]) -> Result<(Track, bool, u8, i64, &[u8])> {
    if raw.len() < UI_HEADER {
        return Err(anyhow!("кадр короче заголовка"));
    }
    if raw[0] != UI_VERSION {
        return Err(anyhow!("незнакомая версия кадра: {}", raw[0]));
    }
    let track = Track::from_code(raw[1]).ok_or_else(|| anyhow!("неизвестная дорожка"))?;
    let keyframe = raw[2] & 1 != 0;
    let codec = (raw[2] >> UI_CODEC_SHIFT) & CODEC_MASK;
    let ts = i64::from_le_bytes(raw[35..43].try_into().expect("восемь байт на месте"));
    Ok((track, keyframe, codec, ts, &raw[UI_HEADER..]))
}

// ── очередь картинки ────────────────────────────────────────────────────────

/// Очередь кадров одной дорожки к одному собеседнику.
///
/// Обычный `mpsc` с `try_send` ронял то, что прилетело последним, — в том числе
/// ключевые кадры. Потерянный ключевой означает секунды рассыпающейся картинки:
/// следующий приходит только по расписанию. Здесь наоборот: ключевой кадр
/// **вытесняет всю очередь**, потому что всё, что стояло перед ним, декодеру уже
/// не понадобится, а обычный кадр в переполненную очередь просто не встаёт.
struct FrameQueue {
    inner: Mutex<VecDeque<Bytes>>,
    ready: tokio::sync::Notify,
    closed: AtomicBool,
    /// Выбросили кадр — и цепочка разорвана: каждый следующий дельта-кадр
    /// ссылается на пропавший, и декодер показал бы из них кашу. До ключевого
    /// кадра дельты не отправляем вовсе.
    broken: AtomicBool,
    /// Сколько кадров пришлось выбросить — это и есть сигнал governor'у, что
    /// исходящий канал не тянет заданный битрейт.
    dropped: AtomicU64,
}

impl FrameQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(VecDeque::with_capacity(VIDEO_QUEUE)),
            ready: tokio::sync::Notify::new(),
            closed: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        })
    }

    /// Поставить кадр в очередь. `true` — цепочка только что порвалась и нужен
    /// ключевой кадр.
    ///
    /// Раньше переполненная очередь выбрасывала один дельта-кадр и спокойно
    /// принимала следующие. Получатель декодировал их поверх дыры, и до
    /// планового ключевого кадра — до трёх секунд — демонстрация стояла или
    /// рассыпалась квадратами. Это и было «лагает».
    fn push(&self, bytes: Bytes, keyframe: bool) -> bool {
        {
            let mut queue = self.inner.lock();
            if keyframe {
                // Всё, что стояло до ключевого, декодер всё равно пропустит.
                self.dropped
                    .fetch_add(queue.len() as u64, Ordering::Relaxed);
                queue.clear();
                self.broken.store(false, Ordering::Relaxed);
            } else if self.broken.load(Ordering::Relaxed) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return false;
            } else if queue.len() >= VIDEO_QUEUE {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.broken.store(true, Ordering::Relaxed);
                return true;
            }
            queue.push_back(bytes);
        }
        self.ready.notify_one();
        false
    }

    fn pop(&self) -> Option<Bytes> {
        self.inner.lock().pop_front()
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        // Именно `notify_one`, а не `notify_waiters`: второй будит только тех,
        // кто уже ждёт, и закрытие в зазоре между «очередь пуста» и «ждём»
        // осталось бы незамеченным. `notify_one` оставляет разрешение впрок.
        self.ready.notify_one();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Забрать и обнулить счётчик выброшенных.
    fn take_dropped(&self) -> u64 {
        self.dropped.swap(0, Ordering::Relaxed)
    }
}

// ── governor битрейта ───────────────────────────────────────────────────────

/// Как часто пересчитываем битрейт.
const GOVERNOR_TICK: Duration = Duration::from_secs(2);
/// Столько тиков без потерь — и можно осторожно прибавить.
const CALM_TICKS: u32 = 2;

/// Потолки: столько дорожка получит, когда собеседник один и канал свободен.
///
/// У демонстрации он выше камеры на порядок, и это не щедрость. Лицо в плитке
/// шириной в ладонь прощает и шум, и мыло; чужой экран разворачивают на весь
/// монитор и читают на нём код — а буквы держатся не на разрешении, а на битах,
/// и при 2.5 Мбит/с на 1080p первая же прокрутка превращала текст в кашу.
const CEILING_VIDEO: u32 = 900_000;
const CEILING_SCREEN: u32 = 8_000_000;
/// Полы: ниже картинка бессмысленна, лучше её выключить, чем показывать кашу.
const FLOOR_VIDEO: u32 = 120_000;
const FLOOR_SCREEN: u32 = 600_000;
/// С чего начинает демонстрация.
///
/// Раньше она с первого кадра шла на потолке — до восьми мегабит. Канал это
/// принимал не сразу: сначала заполнялась очередь в роутере, и голос всех в
/// звонке вставал в неё же. Теперь старт скромный, а дальше — разгон, пока
/// задержка ровная.
const START_SCREEN: u32 = 2_000_000;
/// Потолки, когда собеседник за ретранслятором.
///
/// Через ретранслятор всё соединение — один TCP. Датаграмма голоса там ждёт,
/// пока пройдёт всё, что встало перед ней, включая ключевой кадр экрана. Здесь
/// картинка обязана уступить, иначе разговор превращается в рацию.
const RELAY_CEILING_VIDEO: u32 = 400_000;
const RELAY_CEILING_SCREEN: u32 = 1_500_000;
/// Насколько задержка может вырасти над обычной, прежде чем это считается
/// перегрузкой.
///
/// Выброшенный кадр — запоздалый сигнал: к нему очередь в роутере уже полна, и
/// голос опаздывает на сотни миллисекунд. Рост задержки виден раньше.
const RTT_SLACK: Duration = Duration::from_millis(60);
/// Как долго помним самую низкую задержку. Путь мог смениться, и вчерашний
/// минимум больше не достижим — тогда базу надо отпустить.
const RTT_FLOOR_FOR: Duration = Duration::from_secs(30);
/// Дорожка без кадров дольше этого считается выключенной: её подбор
/// начинается заново, со стартового битрейта.
const TRACK_IDLE: Duration = Duration::from_secs(3);

/// Состояние подбора битрейта по одной дорожке.
struct Governor {
    current: u32,
    calm: u32,
}

// ── соединение с собеседником ───────────────────────────────────────────────

/// Связь с одним собеседником.
struct Peer {
    /// Номер попытки: по нему отличаем своё соединение от того, которым его
    /// успели заменить. Иначе завершение старой сессии выкидывало из таблицы
    /// живую новую, и связь пропадала на ровном месте.
    link: u64,
    connection: Connection,
    video: Arc<FrameQueue>,
    screen: Arc<FrameQueue>,
    /// Мы ли набирали. По направлению обе стороны одинаково решают, какое из
    /// двух встречных соединений оставить.
    outgoing: bool,
    /// Когда соединение поднялось: свежему даём время заговорить.
    born: Instant,
    state: Arc<Link>,
}

/// Всё, что нужно горячему пути приёма, — без единой блокировки.
struct Link {
    author: Id,
    cipher: ChaCha20Poly1305,
    channel_tag: [u8; 4],
    /// Когда от собеседника последний раз пришёл годный кадр, в миллисекундах
    /// от рождения `Media`. Атомик, а не замок: обновляется на каждом пакете.
    heard: AtomicU64,
    // Время создания нужно для таймаута, но не подтверждает приём данных.
    received: AtomicBool,
}

impl Link {
    fn mark_received(&self, now_ms: u64) {
        self.heard.store(now_ms, Ordering::Relaxed);
        self.received.store(true, Ordering::Release);
    }

    fn confirmed(&self, now_ms: u64) -> bool {
        self.received.load(Ordering::Acquire)
            && Duration::from_millis(now_ms.saturating_sub(self.heard.load(Ordering::Relaxed)))
                < SILENT_AFTER
    }
}

/// Попытка дозвониться до участника комнаты.
struct Dial {
    /// С какого момента его ждём — от этого зависит, звоним ли мы сами.
    since: Instant,
    /// Идёт ли попытка прямо сейчас: вторую поверх первой не заводим.
    inflight: bool,
}

/// Кто из двух встречных соединений правильный.
///
/// Правило одинаковое на обеих сторонах: побеждает то, что набирал участник с
/// меньшим идентификатором. Раньше каждая сторона оставляла последнее, что до
/// неё дошло, и порядок прихода у двух машин различался — каждая закрывала
/// ровно то соединение, которое оставила другая, и в итоге не оставалось ни
/// одного.
fn dialed_by_smaller(me: Id, remote: Id, outgoing: bool) -> bool {
    if outgoing {
        me.0 < remote.0
    } else {
        remote.0 < me.0
    }
}

/// Активный звонок.
#[derive(Debug, Clone, Copy)]
struct Call {
    space: SpaceId,
    channel: ChannelId,
}

pub struct Media {
    ctx: Arc<Ctx>,
    endpoint: Endpoint,
    call: RwLock<Option<Call>>,
    peers: RwLock<HashMap<EndpointId, Peer>>,
    outgoing: Mutex<HashMap<Track, u32>>,
    reassembly: Mutex<Reassembly>,
    /// Шифр отправителя и метка комнаты — считаются один раз на вход в звонок,
    /// а не на каждый из полусотни пакетов в секунду.
    ///
    /// За `Arc` он спрятан не ради экономии: `broadcast` обязан отпустить эту
    /// блокировку до того, как возьмёт `peers`, иначе получается встречный
    /// порядок захвата с `join`, который берёт их наоборот. Дешёвый клон
    /// указателя — самый простой способ не держать две блокировки разом.
    sending: RwLock<Option<(Arc<ChaCha20Poly1305>, [u8; 4])>>,
    /// Счётчик nonce общий на все соединения: кадр шифруется один раз и уходит
    /// всем, поэтому и номер у него должен быть один.
    nonce: AtomicU64,
    /// Куда отдавать собранные кадры картинки — интерфейсу.
    sink: RwLock<Option<Sender<Vec<u8>>>>,
    /// Куда отдавать звук — движку звука в ядре.
    audio: RwLock<Option<AudioTap>>,
    /// Сколько кадров выброшено из-за переполнения — видно в логах.
    dropped: Mutex<u64>,
    /// Кого уже пробуем набрать, с какого момента и идёт ли попытка сейчас.
    dialing: Mutex<HashMap<Id, Dial>>,
    /// Подбор битрейта по дорожкам картинки.
    governors: Mutex<HashMap<Track, Governor>>,
    /// Когда по дорожке картинки последний раз уходил кадр.
    sent_at: Mutex<HashMap<Track, Instant>>,
    /// Самая низкая задержка до каждого собеседника и когда её видели.
    rtt_floor: Mutex<HashMap<EndpointId, (Duration, Instant)>>,
    /// Когда последний раз просили свой кодировщик о ключевом кадре.
    keyframe_asked: Mutex<Option<Instant>>,
    /// Замеры связи: свои и присланные другими — для окна «Связь».
    quality: Mutex<LinkBook>,
    links: AtomicU64,
    /// Отсчёт для отметок живости: `Instant` в атомик не положить.
    epoch: Instant,
    /// С кем за этот звонок поднималось медиа-соединение и когда вошли — для
    /// журнала после звонка.
    seen: Mutex<(Option<Instant>, std::collections::BTreeSet<Id>)>,
}

/// Кто был в звонке и сколько он длился — на момент выхода.
pub struct CallTrace {
    pub space: SpaceId,
    pub channel: ChannelId,
    pub peers: Vec<Id>,
    pub length: Duration,
    pub links: LinkReport,
}

impl Media {
    pub fn new(ctx: Arc<Ctx>, endpoint: Endpoint) -> Arc<Self> {
        let media = Arc::new(Self {
            ctx,
            endpoint,
            call: RwLock::new(None),
            peers: RwLock::new(HashMap::new()),
            outgoing: Mutex::new(HashMap::new()),
            reassembly: Mutex::new(Reassembly::default()),
            sending: RwLock::new(None),
            // Со случайного места, а не с нуля: ключ дорожки от запуска к
            // запуску один и тот же, и счёт с нуля повторял бы пары (ключ,
            // nonce) прошлых сессий. Получатель берёт счётчик из кадра, так что
            // старым версиям это не мешает.
            nonce: AtomicU64::new(rand::random::<u64>() >> 1),
            sink: RwLock::new(None),
            audio: RwLock::new(None),
            dropped: Mutex::new(0),
            dialing: Mutex::new(HashMap::new()),
            governors: Mutex::new(HashMap::new()),
            keyframe_asked: Mutex::new(None),
            quality: Mutex::new(LinkBook::default()),
            sent_at: Mutex::new(HashMap::new()),
            rtt_floor: Mutex::new(HashMap::new()),
            links: AtomicU64::new(0),
            epoch: Instant::now(),
            seen: Mutex::new((None, std::collections::BTreeSet::new())),
        });
        media.clone().reconcile_loop();
        media.clone().governor_loop();
        media
    }

    pub fn set_sink(&self, sink: Sender<Vec<u8>>) {
        *self.sink.write() = Some(sink);
    }

    pub fn set_audio(&self, tap: AudioTap) {
        *self.audio.write() = Some(tap);
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Сколько собеседник молчит по этому соединению.
    fn silence(&self, link: &Link) -> Duration {
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(link.heard.load(Ordering::Relaxed)),
        )
    }

    /// Жив ли собеседник: недавно слышали — или соединение ещё слишком молодо,
    /// чтобы судить.
    fn alive(&self, peer: &Peer) -> bool {
        peer.born.elapsed() < SILENT_AFTER || self.silence(&peer.state) < SILENT_AFTER
    }

    pub fn active(&self) -> Option<(SpaceId, ChannelId)> {
        self.call.read().map(|c| (c.space, c.channel))
    }

    pub fn join(self: &Arc<Self>, space: SpaceId, channel: ChannelId) {
        // Смена комнаты — это новая сетка. Старые соединения рвём: иначе к нам
        // продолжали бы идти кадры из покинутого канала, а по ним же считался бы
        // битрейт.
        self.drop_peers("сменили комнату");

        *self.call.write() = Some(Call { space, channel });
        *self.seen.lock() = (Some(Instant::now()), std::collections::BTreeSet::new());
        self.outgoing.lock().clear();
        self.dialing.lock().clear();
        self.governors.lock().clear();

        *self.sending.write() = self.ctx.space(space).map(|s| {
            (
                Arc::new(media_key(&s.key, self.ctx.identity.id())),
                channel_tag(channel),
            )
        });

        tracing::info!(channel = %channel.short(), "вошли в звонок");

        // Не ждём очередного тика сверки: тот, кто уже сидит в канале, известен
        // из присутствия прямо сейчас, и набрать его можно тоже прямо сейчас.
        self.reconcile();
    }

    /// След звонка: с кем говорили и сколько. `None` — не в звонке.
    pub fn trace(&self) -> Option<CallTrace> {
        let call = (*self.call.read())?;
        let (started, peers) = self.seen.lock().clone();
        Some(CallTrace {
            space: call.space,
            channel: call.channel,
            peers: peers.into_iter().collect(),
            length: started.map(|at| at.elapsed()).unwrap_or_default(),
            links: self.link_report(),
        })
    }

    pub fn leave(&self) {
        *self.call.write() = None;
        *self.sending.write() = None;
        self.drop_peers("вышел");
        self.reassembly.lock().clear();
        self.dialing.lock().clear();
        self.governors.lock().clear();
        self.quality.lock().clear();
        tracing::info!("вышли из звонка");
    }

    fn drop_peers(&self, why: &str) {
        // Соединения рвём явно: иначе камера у собеседника ещё секунды будет
        // считать, что мы на связи.
        for (_, peer) in self.peers.write().drain() {
            peer.video.close();
            peer.screen.close();
            peer.connection.close(0u32.into(), why.as_bytes());
        }
    }

    /// С кем медиа-соединение поднято прямо сейчас. Присутствие говорит, кто в
    /// комнате, а это — кого мы на самом деле слышим.
    pub fn connected(&self) -> Vec<Id> {
        self.peers
            .read()
            .values()
            .filter(|peer| peer.state.confirmed(self.now_ms()))
            .map(|peer| peer.state.author)
            .collect()
    }

    /// Кто сейчас в той же комнате — по присутствию.
    pub fn participants(&self) -> Vec<Id> {
        let Some(call) = *self.call.read() else {
            return Vec::new();
        };
        self.ctx
            .presence_of(call.space)
            .into_iter()
            .filter(|p: &Presence| p.voice == Some(call.channel))
            .map(|p| p.author)
            .collect()
    }

    /// Разослать свой кадр всем в комнате.
    ///
    /// Синхронно и намеренно: внутри нет ни одной точки ожидания, а обёртка в
    /// задачу порождала бы под сотню задач в секунду, каждую с копией кадра.
    pub fn broadcast(
        &self,
        track: Track,
        keyframe: bool,
        codec: u8,
        ts: i64,
        data: &[u8],
    ) -> Result<()> {
        // Шифр и метку комнаты забираем сразу и отпускаем блокировку: держать её
        // до `peers` нельзя, иначе встречный порядок захвата с `join`.
        let Some((cipher, tag)) = ({
            let sending = self.sending.read();
            sending.as_ref().map(|(c, t)| (c.clone(), *t))
        }) else {
            return Ok(()); // не в звонке — кадр просто выбрасываем
        };

        let seq = {
            let mut counters = self.outgoing.lock();
            let counter = counters.entry(track).or_insert(0);
            *counter = counter.wrapping_add(1);
            *counter
        };

        let head = |part: u16, parts: u16| Head {
            track,
            keyframe,
            codec,
            channel_tag: tag,
            seq,
            part,
            parts,
            ts,
        };

        // Картинка целиком в один надёжный поток: резать её незачем, а терять
        // куски нельзя. Звук — датаграммами, кусками по размеру пути.
        if track.reliable() {
            let counter = self.nonce.fetch_add(1, Ordering::Relaxed);
            let sealed = Bytes::from(seal_media(&cipher, counter, &head(0, 1), data)?);
            self.sent_at.lock().insert(track, Instant::now());
            let mut broke = false;
            for peer in self.peers.read().values() {
                let queue = if track == Track::Screen {
                    &peer.screen
                } else {
                    &peer.video
                };
                broke |= queue.push(sealed.clone(), keyframe);
            }
            if broke {
                self.want_keyframe();
            }
            return Ok(());
        }

        let connections: Vec<Connection> = self
            .peers
            .read()
            .values()
            .map(|p| p.connection.clone())
            .collect();
        if connections.is_empty() {
            return Ok(());
        }

        let budget = connections
            .iter()
            .filter_map(|c| c.max_datagram_size())
            .min()
            .unwrap_or(SAFE_DATAGRAM)
            .saturating_sub(OVERHEAD)
            .max(256);

        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![data]
        } else {
            data.chunks(budget).collect()
        };
        let parts =
            u16::try_from(chunks.len()).map_err(|_| anyhow!("кадр слишком фрагментирован"))?;

        for (index, chunk) in chunks.iter().enumerate() {
            let counter = self.nonce.fetch_add(1, Ordering::Relaxed);
            let sealed = Bytes::from(seal_media(
                &cipher,
                counter,
                &head(index as u16, parts),
                chunk,
            )?);
            for connection in &connections {
                // Потеря кадра здесь — норма и лучше, чем ожидание ретрансмита.
                if let Err(err) = connection.send_datagram(sealed.clone()) {
                    tracing::trace!(%err, "датаграмма не ушла");
                }
            }
        }
        Ok(())
    }

    /// Попросить свой кодировщик о ключевом кадре — не чаще, чем раз в
    /// [`KEYFRAME_COOLDOWN`].
    fn want_keyframe(&self) {
        let mut asked = self.keyframe_asked.lock();
        if asked.is_some_and(|at| at.elapsed() < KEYFRAME_COOLDOWN) {
            return;
        }
        *asked = Some(Instant::now());
        drop(asked);
        let _ = self.ctx.notices.send(Notice::Keyframe);
    }

    /// Попросить собеседника о ключевом кадре: у нас дыра в его картинке.
    ///
    /// Без этого получатель ждал планового ключевого кадра — до трёх секунд
    /// стоп-кадра на каждую потерю. Уходит пингом всем: так проще, чем искать
    /// соединение, а остальные увидят, что просьба не им, и пропустят.
    pub fn request_keyframe(&self, author: Id, track: Track) -> Result<()> {
        let mut payload = Vec::with_capacity(2 + author.0.len());
        payload.push(PING_WANT_KEYFRAME);
        payload.push(track.code());
        payload.extend_from_slice(&author.0);
        self.broadcast(Track::Ping, false, 0, 0, &payload)
    }

    /// Приём от одного собеседника: датаграммы со звуком и потоки с картинкой.
    ///
    /// `outgoing` — набирали ли мы сами: по направлению обе стороны одинаково
    /// решают, какое из встречных соединений оставить.
    async fn pump(self: Arc<Self>, connection: Connection, outgoing: bool) {
        let remote = connection.remote_id();
        let author = Id(*remote.as_bytes());

        // Ключ и метка комнаты — на всё время связи, а не на каждый пакет.
        let Some((call, key)) = ({
            let call = *self.call.read();
            call.and_then(|c| self.ctx.space(c.space).map(|s| (c, s.key)))
        }) else {
            connection.close(0u32.into(), "мы не в звонке".as_bytes());
            return;
        };
        if self.ctx.is_removed(call.space, author) {
            connection.close(0u32.into(), "исключён".as_bytes());
            return;
        }
        let link = Arc::new(Link {
            author,
            cipher: media_key(&key, author),
            channel_tag: channel_tag(call.channel),
            heard: AtomicU64::new(self.now_ms()),
            received: AtomicBool::new(false),
        });

        let id = self.links.fetch_add(1, Ordering::Relaxed);
        let video = FrameQueue::new();
        let screen = FrameQueue::new();

        let replaced = {
            let mut peers = self.peers.write();
            // Пока поднималась связь, мы могли выйти или перейти в другую
            // комнату. Такое соединение — из прошлого: его кадры шли бы в
            // движок, а сверка, видя «не в звонке», уже не закрыла бы его.
            let still_here =
                self.call.read().map(|c| (c.space, c.channel)) == Some((call.space, call.channel));
            if !still_here {
                drop(peers);
                connection.close(0u32.into(), "уже не в этой комнате".as_bytes());
                return;
            }
            // Встречный дозвон: две стороны подняли связь одновременно. Какое
            // оставить — решает правило, одинаковое на обеих сторонах, а не
            // порядок прихода, который у двух машин различается.
            if let Some(old) = peers.get(&remote) {
                let me = self.ctx.identity.id();
                let old_quiet = self.silence(&old.state) >= QUIET_FOR_REPLACE;
                let keep_old = !old_quiet
                    && dialed_by_smaller(me, author, old.outgoing)
                    && !dialed_by_smaller(me, author, outgoing);
                if keep_old {
                    drop(peers);
                    connection.close(0u32.into(), "есть другое соединение".as_bytes());
                    return;
                }
            }
            peers.insert(
                remote,
                Peer {
                    link: id,
                    connection: connection.clone(),
                    video: video.clone(),
                    screen: screen.clone(),
                    outgoing,
                    born: Instant::now(),
                    state: link.clone(),
                },
            )
        };
        if let Some(old) = replaced {
            // Лишнее закрываем, иначе кадры пошли бы в оба ствола сразу.
            old.video.close();
            old.screen.close();
            old.connection
                .close(0u32.into(), "есть другое соединение".as_bytes());
        }
        self.dialing.lock().remove(&author);
        self.seen.lock().1.insert(author);
        // Собеседник мог перезайти, и номера его кадров начались с нуля. Всё,
        // что помнила о нём сборка, относится к прошлой жизни и только мешает.
        self.reassembly.lock().forget(author);
        tracing::debug!(peer = %remote.fmt_short(), outgoing, "медиа-соединение поднято");

        // Новый собеседник не увидит картинку до ближайшего ключевого кадра, а
        // тот приходит по расписанию — до нескольких секунд чёрного экрана.
        // Поэтому просим кодировщик выдать ключевой прямо сейчас.
        let _ = self.ctx.notices.send(Notice::Keyframe);

        let writers = vec![
            tokio::spawn(write_track(connection.clone(), video.clone())),
            tokio::spawn(write_track(connection.clone(), screen.clone())),
        ];
        let reader = tokio::spawn(read_tracks(self.clone(), connection.clone(), link.clone()));

        loop {
            match connection.read_datagram().await {
                Ok(raw) => self.on_packet(&link, &raw),
                Err(err) => {
                    tracing::debug!(peer = %remote.fmt_short(), %err, "медиа-соединение закрыто");
                    break;
                }
            }
        }

        video.close();
        screen.close();
        for writer in writers {
            writer.abort();
        }
        reader.abort();

        // Убираем себя, только если нас ещё не подменили новым соединением.
        let mut peers = self.peers.write();
        if peers.get(&remote).map(|p| p.link) == Some(id) {
            peers.remove(&remote);
        }
    }

    fn on_packet(&self, link: &Link, raw: &[u8]) {
        let Some((head, data)) = open_media(&link.cipher, raw) else {
            return; // чужой ключ, подмена или мусор
        };
        if head.channel_tag != link.channel_tag {
            return; // кадр из другой комнаты
        }
        link.mark_received(self.now_ms());
        if head.track == Track::Ping {
            // Своё дело он уже сделал — отметил, что собеседник на связи. Но
            // может ещё и нести просьбу о ключевом кадре.
            if keyframe_wanted_from(&data, self.ctx.identity.id()) {
                self.want_keyframe();
            } else if let Some(links) = quality::decode(&data) {
                self.quality.lock().hear(link.author, links);
            }
            return;
        }

        let Some(frame) = self.reassembly.lock().push(link.author, head, data) else {
            return;
        };

        // Звук разбирает движок ядра: джиттер-буфер, восстановление потерь и
        // сведение в один поток. В вебвью он больше не ходит по кадру.
        if frame.track.is_audio() {
            let tap = self.audio.read().clone();
            if let Some(tap) = tap {
                tap(AudioPacket {
                    author: link.author,
                    track: frame.track,
                    seq: frame.seq,
                    codec: frame.codec,
                    data: frame.data,
                });
            }
            return;
        }

        let frame = encode_for_ui(
            link.author,
            frame.track,
            frame.keyframe,
            frame.codec,
            frame.ts,
            frame.seq,
            &frame.data,
        );
        {
            if let Some(sink) = self.sink.read().as_ref() {
                // Очередь переполнена — значит интерфейс не успевает. Кадр
                // выбрасываем: показать его с опозданием всё равно нельзя.
                if sink.try_send(frame).is_err() {
                    let mut dropped = self.dropped.lock();
                    *dropped += 1;
                    if *dropped % 300 == 1 {
                        tracing::debug!(
                            dropped = *dropped,
                            "интерфейс не успевает, кадры теряются"
                        );
                    }
                }
            }
        }
    }

    /// Раз в секунду сверяем, кто в комнате, и держим сетку соединений.
    fn reconcile_loop(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(RECONCILE.min(PING_EVERY));
            loop {
                ticker.tick().await;
                if self.endpoint.is_closed() {
                    return;
                }
                self.reconcile();
                // Отметка живости — тем же тиком: отдельный таймер ради
                // сорока пяти байт в секунду не нужен.
                if self.call.read().is_some() {
                    // Заодно — отчёт о своей связи: остальным видно, у кого
                    // беда, а не только что мы живы.
                    let report = quality::encode(&self.measure_links());
                    let _ = self.broadcast(Track::Ping, false, 0, 0, &report);
                }
            }
        });
    }

    /// Один проход сверки: убрать замолчавших и дозвониться до всех, кого в
    /// сетке нет.
    fn reconcile(self: &Arc<Self>) {
        if self.call.read().is_none() {
            return;
        }
        let me = self.ctx.identity.id();
        let participants = self.participants();

        self.drop_silent(&participants);

        for participant in participants {
            if participant == me {
                continue;
            }
            let Ok(peer) = iroh::PublicKey::from_bytes(&participant.0) else {
                continue;
            };
            if self.peers.read().contains_key(&peer) {
                self.dialing.lock().remove(&participant);
                continue;
            }

            // Обычно набирает тот, чей идентификатор меньше: иначе получили бы
            // две встречные связи. Но если у него не выходит — а при
            // одностороннем недружелюбном NAT так и бывает, — через несколько
            // секунд пробуем и мы. Встречный дозвон разрулит `pump`: лишнее
            // соединение он закроет по правилу, одинаковому для обеих сторон.
            {
                let mut dialing = self.dialing.lock();
                let dial = dialing.entry(participant).or_insert_with(|| Dial {
                    since: Instant::now(),
                    inflight: false,
                });
                if dial.inflight {
                    continue; // прежняя попытка ещё идёт — вторая её только вытеснит
                }
                if me.0 > participant.0 && dial.since.elapsed() < DIAL_FALLBACK {
                    continue;
                }
                dial.inflight = true;
            }

            let media = self.clone();
            tokio::spawn(async move {
                let attempt = tokio::time::timeout(
                    DIAL_TIMEOUT,
                    media.endpoint.connect(EndpointAddr::from(peer), MEDIA_ALPN),
                )
                .await;
                if let Some(dial) = media.dialing.lock().get_mut(&participant) {
                    dial.inflight = false;
                }
                match attempt {
                    Ok(Ok(connection)) => media.pump(connection, true).await,
                    Ok(Err(err)) => {
                        tracing::debug!(peer = %peer.fmt_short(), %err, "звонок не дозвонился")
                    }
                    Err(_) => {
                        tracing::debug!(peer = %peer.fmt_short(), "звонок: собеседник не ответил вовремя")
                    }
                }
            });
        }
    }

    /// Закрыть соединения, по которым давно ничего не приходит.
    ///
    /// QUIC узнаёт о смерти пути только по собственному таймауту, и всё это время
    /// мёртвое соединение занимало место живого: сверка видела «уже на связи» и
    /// не набирала человека заново. Отсюда и «зашёл в комнату через полчаса — не
    /// соединяет, помогает только перезайти».
    ///
    /// Того, кого в комнате больше нет, тоже отпускаем — но только когда он ещё
    /// и замолчал: присутствие пропадает и на ровном месте, при перестройке роя,
    /// а живой звонок из-за этого рвать нельзя.
    fn drop_silent(&self, participants: &[Id]) {
        let dead: Vec<EndpointId> = self
            .peers
            .read()
            .iter()
            .filter(|(_, peer)| !self.alive(peer))
            .map(|(id, _)| *id)
            .collect();
        if dead.is_empty() {
            return;
        }
        let mut peers = self.peers.write();
        for id in dead {
            let Some(peer) = peers.remove(&id) else {
                continue;
            };
            let inside = participants.contains(&peer.state.author);
            tracing::info!(
                peer = %id.fmt_short(),
                inside,
                "собеседник замолчал — соединение закрыто, наберём заново"
            );
            peer.video.close();
            peer.screen.close();
            peer.connection.close(0u32.into(), "молчание".as_bytes());
        }
    }

    /// Подбор битрейта картинки под то, что реально утекает в провод.
    ///
    /// Раньше битрейт был прибит гвоздями: 500 кбит/с камера и 2.5 Мбит/с экран,
    /// независимо ни от числа собеседников, ни от канала. В сетке на шестерых с
    /// демонстрацией это пятнадцать мегабит исходящего — не деградация, а
    /// коллапс: очередь переполняется и дропает всё подряд, включая звук.
    ///
    /// Сигнал берём не из статистики транспорта, а из собственных очередей: если
    /// кадры пришлось выбрасывать, значит канал не принял заданный битрейт. Это
    /// прямее любого счётчика потерь и не зависит от версии iroh.
    fn governor_loop(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(GOVERNOR_TICK);
            loop {
                ticker.tick().await;
                if self.endpoint.is_closed() {
                    return;
                }
                if self.call.read().is_none() {
                    continue;
                }

                // Сетка платит за каждого собеседника отдельной копией кадра,
                // поэтому потолок на дорожку делится на число слушателей.
                let listeners = self.peers.read().len().max(1) as u32;
                let (congested, relayed) = self.path_pressure();

                for (track, ceiling, relay_ceiling, floor, start) in [
                    (
                        Track::Video,
                        CEILING_VIDEO,
                        RELAY_CEILING_VIDEO,
                        FLOOR_VIDEO,
                        CEILING_VIDEO,
                    ),
                    (
                        Track::Screen,
                        CEILING_SCREEN,
                        RELAY_CEILING_SCREEN,
                        FLOOR_SCREEN,
                        START_SCREEN,
                    ),
                ] {
                    let dropped: u64 = self
                        .peers
                        .read()
                        .values()
                        .map(|p| {
                            if track == Track::Screen {
                                p.screen.take_dropped()
                            } else {
                                p.video.take_dropped()
                            }
                        })
                        .sum();

                    let ceiling = if relayed { relay_ceiling } else { ceiling };
                    let share = (ceiling / listeners).max(floor);
                    let idle = self
                        .sent_at
                        .lock()
                        .get(&track)
                        .is_none_or(|at| at.elapsed() > TRACK_IDLE);

                    let mut governors = self.governors.lock();
                    // Выключенная дорожка подбирается заново: иначе включённая
                    // через минуту демонстрация сразу получила бы весь потолок,
                    // до которого подбор успел дорасти вхолостую.
                    if idle {
                        governors.remove(&track);
                        continue;
                    }
                    let state = governors.entry(track).or_insert(Governor {
                        current: start.min(share),
                        calm: 0,
                    });
                    let next = next_bitrate(state, dropped > 0 || congested, share, floor);

                    // Шлём каждый тик, а не только при смене: интерфейс
                    // поднимает кодировщик со своими настройками, и молчание
                    // подбора оставило бы его на них навсегда. Мелкие подвижки
                    // интерфейс отбрасывает сам.
                    state.current = next;
                    let _ = self.ctx.notices.send(Notice::Bitrate {
                        track: track.name(),
                        bps: next,
                    });
                }
            }
        });
    }

    /// Замерить связь со всеми собеседниками: задержка, потери, путь.
    fn measure_links(&self) -> Vec<LinkStat> {
        let samples: Vec<Sample> = self
            .peers
            .read()
            .values()
            .filter_map(|peer| {
                let paths = peer.connection.paths();
                // Выбранный путь iroh держит один на человека, а не на
                // соединение: после переезда пути у медиа-соединения его может
                // не оказаться вовсе, и собеседник пропадал из окна «Связь» до
                // перезахода. Тогда берём лучший прямой, иначе любой открытый.
                let path = paths
                    .iter()
                    .find(|path| path.is_selected())
                    .or_else(|| {
                        paths
                            .iter()
                            .filter(|path| path.is_ip())
                            .min_by_key(|path| path.stats().rtt)
                    })
                    .or_else(|| paths.iter().next())?;
                let stats = path.stats();
                Some(Sample {
                    peer: peer.state.author,
                    rtt: stats.rtt,
                    relay: path.is_relay(),
                    lost: stats.lost_packets,
                    sent: stats.udp_tx.datagrams,
                })
            })
            .collect();
        self.quality.lock().measure(&samples).to_vec()
    }

    /// Связь в звонке для окна «Связь»: своя и та, что прислали другие.
    pub fn link_report(&self) -> LinkReport {
        self.quality.lock().report()
    }

    /// Растёт ли задержка хоть до кого-то и идёт ли кто-то через ретранслятор.
    ///
    /// Задержку сравниваем с самой низкой за последние полминуты: абсолютное
    /// значение ничего не говорит — сосед за океаном и сосед за стенкой.
    fn path_pressure(&self) -> (bool, bool) {
        let mut congested = false;
        let mut relayed = false;
        let peers: Vec<(EndpointId, Connection)> = self
            .peers
            .read()
            .iter()
            .map(|(id, peer)| (*id, peer.connection.clone()))
            .collect();
        let mut floors = self.rtt_floor.lock();
        floors.retain(|id, _| peers.iter().any(|(peer, _)| peer == id));
        for (id, connection) in peers {
            let paths = connection.paths();
            let Some(path) = paths.iter().find(|path| path.is_selected()) else {
                continue;
            };
            relayed |= path.is_relay();
            let rtt = path.rtt();
            if rtt.is_zero() {
                continue;
            }
            let floor = floors.entry(id).or_insert((rtt, Instant::now()));
            if rtt <= floor.0 || floor.1.elapsed() > RTT_FLOOR_FOR {
                *floor = (rtt, Instant::now());
            }
            congested |= rtt > floor.0 + RTT_SLACK;
        }
        (congested, relayed)
    }
}

/// Следующий битрейт дорожки.
///
/// Вниз — сразу и заметно: мелкий шаг на переполненном канале означал бы ещё
/// несколько секунд опаздывающего голоса. Вверх — осторожно и только после
/// нескольких спокойных тиков: канал мог освободиться на миг.
fn next_bitrate(state: &mut Governor, pressed: bool, share: u32, floor: u32) -> u32 {
    if pressed {
        state.calm = 0;
        return (state.current * 7 / 10).max(floor);
    }
    if state.current > share {
        // Потолок упал — собеседников стало больше или путь ушёл на
        // ретранслятор. Ждать здесь нечего.
        return share;
    }
    state.calm += 1;
    if state.calm < CALM_TICKS {
        return state.current;
    }
    state.calm = 0;
    (state.current + state.current / 7).min(share)
}

/// Просит ли пинг ключевой кадр именно у нас.
fn keyframe_wanted_from(ping: &[u8], me: Id) -> bool {
    ping.len() == 2 + me.0.len() && ping[0] == PING_WANT_KEYFRAME && ping[2..] == me.0[..]
}

/// Отправка кадров одной дорожки — одним долгоживущим потоком, кадр за кадром.
///
/// Не поток на кадр: доставку это давало, а порядок — нет. Кодек не терпит
/// перестановки, дельта-кадр раньше своего предшественника превращает картинку
/// в кашу, которая не восстанавливается. Здесь порядок гарантирован самим QUIC.
///
/// И не один поток на всё: камера и демонстрация экрана раньше делили ствол, и
/// ключевой кадр экрана на двести килобайт вставал поперёк дороги камере.
async fn write_track(connection: Connection, queue: Arc<FrameQueue>) {
    let Ok(mut stream) = connection.open_uni().await else {
        return;
    };
    loop {
        let Some(frame) = queue.pop() else {
            if queue.is_closed() {
                break;
            }
            queue.ready.notified().await;
            continue;
        };
        let header = (frame.len() as u32).to_le_bytes();
        if stream.write_all(&header).await.is_err() || stream.write_all(&frame).await.is_err() {
            break;
        }
    }
    let _ = stream.finish();
}

/// Приём кадров картинки. Потоков теперь несколько — по одному на дорожку,
/// поэтому принимаем их в цикле, а каждый читаем строго последовательно:
/// порядок обработки так же важен, как порядок доставки.
async fn read_tracks(media: Arc<Media>, connection: Connection, link: Arc<Link>) {
    while let Ok(stream) = connection.accept_uni().await {
        tokio::spawn(read_frames(media.clone(), stream, link.clone()));
    }
}

async fn read_frames(media: Arc<Media>, mut stream: iroh::endpoint::RecvStream, link: Arc<Link>) {
    let mut header = [0u8; 4];
    loop {
        if stream.read_exact(&mut header).await.is_err() {
            break;
        }
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_FRAME_BYTES {
            break; // мусор или попытка съесть память
        }
        let mut frame = vec![0u8; len];
        if stream.read_exact(&mut frame).await.is_err() {
            break;
        }
        media.on_packet(&link, &frame);
    }
}

/// Сборка кадров из фрагментов.
///
/// Датаграммы приходят без гарантий порядка и доставки, поэтому кадр
/// собирается по частям, а недособранные через окно выбрасываются: ждать
/// потерянный фрагмент в реальном времени бессмысленно.
#[derive(Default)]
struct Reassembly {
    pending: HashMap<(Id, Track, u32), Partial>,
    /// Самый свежий номер кадра, который видели от каждой дорожки.
    /// Окно чистки считается от него, а не от номера текущего пакета: иначе
    /// один опоздавший фрагмент выбрасывал бы всё, что новее его.
    newest: HashMap<(Id, Track), u32>,
}

struct Partial {
    parts: Vec<Option<Vec<u8>>>,
    filled: usize,
    keyframe: bool,
    codec: u8,
    ts: i64,
}

/// Собранный кадр. Куда его дальше — в движок звука или в вебвью — решает
/// `on_packet` по дорожке.
#[derive(Debug)]
struct Frame {
    track: Track,
    keyframe: bool,
    codec: u8,
    ts: i64,
    seq: u32,
    data: Vec<u8>,
}

impl Reassembly {
    fn push(&mut self, author: Id, head: Head, data: Vec<u8>) -> Option<Frame> {
        if head.parts == 0 || head.part >= head.parts {
            return None;
        }

        // Однофрагментный кадр — самый частый случай для звука, не заводим запись.
        if head.parts == 1 {
            return Some(Frame {
                track: head.track,
                keyframe: head.keyframe,
                codec: head.codec,
                ts: head.ts,
                seq: head.seq,
                data,
            });
        }

        let key = (author, head.track, head.seq);
        let entry = self.pending.entry(key).or_insert_with(|| Partial {
            parts: vec![None; head.parts as usize],
            filled: 0,
            keyframe: head.keyframe,
            codec: head.codec,
            ts: head.ts,
        });

        if entry.parts.len() != head.parts as usize {
            return None; // пир противоречит сам себе
        }
        if entry.parts[head.part as usize].is_none() {
            entry.filled += 1;
            entry.parts[head.part as usize] = Some(data);
        }

        if entry.filled == entry.parts.len() {
            let done = self.pending.remove(&key).expect("запись только что была");
            let mut whole = Vec::new();
            for part in done.parts.into_iter().flatten() {
                whole.extend_from_slice(&part);
            }
            self.forget_older_than(author, head.track, head.seq);
            return Some(Frame {
                track: head.track,
                keyframe: done.keyframe,
                codec: done.codec,
                ts: done.ts,
                seq: head.seq,
                data: whole,
            });
        }

        self.forget_older_than(author, head.track, head.seq);
        None
    }

    /// Выбрасываем то, что уже не догонит: иначе потерянный фрагмент держал бы
    /// память до конца звонка.
    fn forget_older_than(&mut self, author: Id, track: Track, seq: u32) {
        let newest = self.newest.entry((author, track)).or_insert(seq);
        // Пакеты приходят вперемешку, и опоздавший не должен сдвигать границу
        // назад: иначе он выбросит из сборки всё, что новее его самого.
        if seq > *newest {
            *newest = seq;
        }
        let newest = *newest;

        let window = REASSEMBLY_WINDOW as u32;
        self.pending.retain(|(a, t, s), _| {
            *a != author || *t != track || newest.saturating_sub(*s) < window
        });
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.newest.clear();
    }

    /// Забыть всё об одном собеседнике — он перезашёл, и счёт кадров у него
    /// начался заново. Без этого его новые кадры с маленькими номерами
    /// считались бы безнадёжно устаревшими и выбрасывались из сборки.
    fn forget(&mut self, author: Id) {
        self.pending.retain(|(a, _, _), _| *a != author);
        self.newest.retain(|(a, _), _| *a != author);
    }
}

/// Приём входящих медиа-соединений.
#[derive(Clone)]
pub struct MediaProtocol {
    media: Arc<Media>,
}

impl MediaProtocol {
    pub fn new(media: Arc<Media>) -> Self {
        Self { media }
    }
}

impl std::fmt::Debug for MediaProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MediaProtocol")
    }
}

impl ProtocolHandler for MediaProtocol {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.media.clone().pump(connection, false).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_connection_needs_a_packet_before_counting_as_connected() {
        let link = Link {
            author: author(1),
            cipher: cipher(),
            channel_tag: [0; 4],
            heard: AtomicU64::new(100),
            received: AtomicBool::new(false),
        };
        assert!(!link.confirmed(101));
        link.mark_received(200);
        assert!(link.confirmed(201));
        assert!(!link.confirmed(200 + SILENT_AFTER.as_millis() as u64));
    }

    fn head(seq: u32, part: u16, parts: u16) -> Head {
        Head {
            track: Track::Video,
            keyframe: true,
            codec: 1,
            channel_tag: [2, 2, 2, 2],
            seq,
            part,
            parts,
            ts: 1234,
        }
    }

    fn cipher() -> ChaCha20Poly1305 {
        media_key(&[7u8; 32], Id([9u8; 32]))
    }

    fn author(n: u8) -> Id {
        Id([n; 32])
    }

    // ── формат провода ──────────────────────────────────────────────────────

    #[test]
    fn header_round_trips() {
        let original = Head {
            track: Track::ScreenAudio,
            keyframe: false,
            codec: CODEC_MASK,
            channel_tag: [1, 2, 3, 4],
            seq: 4_000_000_000,
            part: 7,
            parts: 9,
            ts: -1_234_567_890,
        };
        let mut raw = Vec::new();
        original.write(&mut raw);
        assert_eq!(raw.len(), HEADER, "заголовок обязан быть ровно {HEADER}");
        assert_eq!(Head::read(&raw), Some(original));
    }

    #[test]
    fn sealed_frame_round_trips() {
        let cipher = cipher();
        let sealed = seal_media(&cipher, 42, &head(1, 0, 1), b"payload").unwrap();
        let (out, data) = open_media(&cipher, &sealed).expect("кадр открывается");
        assert_eq!(out, head(1, 0, 1));
        assert_eq!(data, b"payload");
    }

    #[test]
    fn overhead_is_what_we_promised() {
        let sealed = seal_media(&cipher(), 0, &head(1, 0, 1), &[0u8; 80]).unwrap();
        assert_eq!(
            sealed.len() - 80,
            WIRE_OVERHEAD,
            "служебного на кадр должно быть {WIRE_OVERHEAD} байт"
        );
        // Ради этого всё и затевалось: раньше на восемьдесят байт голоса
        // приходилось сто пятьдесят два байта служебного.
        assert!(
            sealed.len() < 130,
            "датаграмма со звуком раздулась: {}",
            sealed.len()
        );
    }

    #[test]
    fn frame_from_another_sender_does_not_open() {
        let sealed = seal_media(&cipher(), 1, &head(1, 0, 1), b"secret").unwrap();
        // Ключ выводится из идентификатора отправителя, а тот берётся из
        // соединения. Подставить чужое авторство больше нельзя.
        let someone_else = media_key(&[7u8; 32], Id([1u8; 32]));
        assert!(open_media(&someone_else, &sealed).is_none());
    }

    #[test]
    fn tampered_frame_is_rejected() {
        let cipher = cipher();
        let mut sealed = seal_media(&cipher, 1, &head(1, 0, 1), b"payload").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(open_media(&cipher, &sealed).is_none());
    }

    #[test]
    fn short_frame_is_rejected() {
        assert!(open_media(&cipher(), &[0u8; 8]).is_none());
        assert!(open_media(&cipher(), &[]).is_none());
    }

    #[test]
    fn every_frame_gets_its_own_nonce() {
        let cipher = cipher();
        let first = seal_media(&cipher, 0, &head(1, 0, 1), b"same").unwrap();
        let second = seal_media(&cipher, 1, &head(1, 0, 1), b"same").unwrap();
        assert_ne!(
            first, second,
            "одинаковый шифртекст означал бы повтор nonce, а с ним потерю защиты"
        );
    }

    // ── очередь картинки ────────────────────────────────────────────────────

    #[test]
    fn keyframe_clears_the_backlog() {
        let queue = FrameQueue::new();
        for _ in 0..VIDEO_QUEUE {
            queue.push(Bytes::from_static(b"delta"), false);
        }
        queue.push(Bytes::from_static(b"key"), true);

        assert_eq!(
            queue.pop().as_deref(),
            Some(&b"key"[..]),
            "ключевой кадр обязан вытеснить накопившееся, а не встать за ним"
        );
        assert!(queue.pop().is_none(), "после вытеснения очередь пуста");
    }

    #[test]
    fn full_queue_drops_deltas_and_counts_them() {
        let queue = FrameQueue::new();
        for _ in 0..VIDEO_QUEUE * 2 {
            queue.push(Bytes::from_static(b"delta"), false);
        }
        let mut count = 0;
        while queue.pop().is_some() {
            count += 1;
        }
        assert_eq!(count, VIDEO_QUEUE, "очередь не должна расти без предела");
        assert_eq!(
            queue.take_dropped(),
            VIDEO_QUEUE as u64,
            "выброшенное обязано считаться: по нему governor снижает битрейт"
        );
    }

    #[test]
    fn after_a_drop_deltas_wait_for_a_keyframe() {
        let queue = FrameQueue::new();
        for _ in 0..VIDEO_QUEUE {
            assert!(!queue.push(Bytes::from_static(b"delta"), false));
        }
        assert!(
            queue.push(Bytes::from_static(b"lost"), false),
            "первая потеря обязана попросить ключевой кадр"
        );
        while queue.pop().is_some() {}

        assert!(
            !queue.push(Bytes::from_static(b"orphan"), false),
            "повторно не просим — просьба уже ушла"
        );
        assert!(
            queue.pop().is_none(),
            "дельта после дыры ссылается на пропавший кадр — слать её нельзя, хоть место и есть"
        );

        queue.push(Bytes::from_static(b"key"), true);
        queue.push(Bytes::from_static(b"delta"), false);
        assert_eq!(queue.pop().as_deref(), Some(&b"key"[..]));
        assert_eq!(
            queue.pop().as_deref(),
            Some(&b"delta"[..]),
            "с ключевого кадра цепочка снова целая"
        );
    }

    #[test]
    fn pressure_cuts_bitrate_at_once_and_calm_raises_it_slowly() {
        let mut state = Governor {
            current: 2_000_000,
            calm: 0,
        };
        let down = next_bitrate(&mut state, true, 8_000_000, FLOOR_SCREEN);
        assert_eq!(down, 1_400_000, "под давлением — сразу на треть вниз");

        state.current = down;
        assert_eq!(
            next_bitrate(&mut state, false, 8_000_000, FLOOR_SCREEN),
            down,
            "один спокойный тик — ещё не повод прибавлять"
        );
        let up = next_bitrate(&mut state, false, 8_000_000, FLOOR_SCREEN);
        assert!(up > down && up < down * 6 / 5, "вверх — понемногу: {up}");
    }

    #[test]
    fn bitrate_never_leaves_its_corridor() {
        let mut state = Governor {
            current: FLOOR_SCREEN,
            calm: 0,
        };
        assert_eq!(
            next_bitrate(&mut state, true, 8_000_000, FLOOR_SCREEN),
            FLOOR_SCREEN
        );

        let mut state = Governor {
            current: 8_000_000,
            calm: 0,
        };
        assert_eq!(
            next_bitrate(&mut state, false, RELAY_CEILING_SCREEN, FLOOR_SCREEN),
            RELAY_CEILING_SCREEN,
            "ушли на ретранслятор — потолок опускается сразу, без разгона вниз"
        );
    }

    #[test]
    fn keyframe_request_is_only_for_its_addressee() {
        let me = author(1);
        let mut ping = vec![PING_WANT_KEYFRAME, Track::Screen.code()];
        ping.extend_from_slice(&me.0);
        assert!(keyframe_wanted_from(&ping, me));
        assert!(!keyframe_wanted_from(&ping, author(2)), "просьба к другому");
        assert!(
            !keyframe_wanted_from(&[], me),
            "обычный пинг ничего не просит"
        );
        assert!(!keyframe_wanted_from(&ping[..10], me), "обрезанная просьба");
    }

    // ── сборка кадров ───────────────────────────────────────────────────────

    #[test]
    fn single_part_frame_passes_straight_through() {
        let mut r = Reassembly::default();
        let out = r
            .push(author(1), head(1, 0, 1), b"audio".to_vec())
            .expect("кадр целиком");
        assert_eq!(out.data, b"audio");
        assert!(
            r.pending.is_empty(),
            "однофрагментный кадр не должен копиться"
        );
    }

    #[test]
    fn fragments_reassemble_in_order() {
        let mut r = Reassembly::default();
        assert!(r.push(author(1), head(7, 0, 3), b"aaa".to_vec()).is_none());
        assert!(r.push(author(1), head(7, 2, 3), b"ccc".to_vec()).is_none());
        let out = r
            .push(author(1), head(7, 1, 3), b"bbb".to_vec())
            .expect("кадр собрался");
        assert_eq!(out.data, b"aaabbbccc", "порядок должен быть по индексу");
    }

    #[test]
    fn duplicate_fragment_does_not_break_assembly() {
        let mut r = Reassembly::default();
        assert!(r.push(author(1), head(3, 0, 2), b"aa".to_vec()).is_none());
        assert!(
            r.push(author(1), head(3, 0, 2), b"aa".to_vec()).is_none(),
            "дубль не считается"
        );
        let out = r
            .push(author(1), head(3, 1, 2), b"bb".to_vec())
            .expect("кадр собрался");
        assert_eq!(out.data, b"aabb");
    }

    #[test]
    fn lost_fragment_is_eventually_forgotten() {
        let mut r = Reassembly::default();
        r.push(author(1), head(1, 0, 2), b"aa".to_vec());
        assert_eq!(r.pending.len(), 1);

        // Кадры продолжают идти, потерянный уезжает за окно сборки.
        for seq in 2..(REASSEMBLY_WINDOW as u32 + 4) {
            r.push(author(1), head(seq, 0, 2), b"xx".to_vec());
        }
        assert!(
            r.pending.len() < REASSEMBLY_WINDOW + 2,
            "недособранные кадры обязаны выбрасываться, накопилось {}",
            r.pending.len()
        );
    }

    #[test]
    fn late_packet_does_not_purge_newer_frames() {
        let mut r = Reassembly::default();
        // Ждём вторую половину свежего кадра.
        assert!(r.push(author(1), head(40, 0, 2), b"aa".to_vec()).is_none());
        // Прилетает половинка давно устаревшего кадра.
        assert!(r.push(author(1), head(1, 0, 2), b"zz".to_vec()).is_none());
        // Свежий кадр обязан дособраться, а не пропасть из-за опоздавшего.
        let out = r.push(author(1), head(40, 1, 2), b"bb".to_vec());
        assert!(
            out.is_some(),
            "опоздавший пакет не должен ронять свежие кадры"
        );
        assert_eq!(out.unwrap().data, b"aabb");
    }

    #[test]
    fn frames_from_two_people_do_not_mix() {
        let mut r = Reassembly::default();
        assert!(r.push(author(1), head(5, 0, 2), b"aa".to_vec()).is_none());
        assert!(r.push(author(2), head(5, 0, 2), b"XX".to_vec()).is_none());

        let first = r
            .push(author(1), head(5, 1, 2), b"bb".to_vec())
            .expect("кадр первого собрался");
        assert_eq!(first.data, b"aabb", "куски не должны перепутаться");
        assert_eq!(first.seq, 5);
    }

    #[test]
    fn rejoined_author_starts_fresh() {
        let mut r = Reassembly::default();
        // Долгий звонок: номера кадров ушли далеко вперёд.
        assert!(r
            .push(author(1), head(90_000, 0, 2), b"aa".to_vec())
            .is_none());
        r.forget(author(1));
        // Человек перезашёл, счёт начался с единицы.
        assert!(r.push(author(1), head(1, 0, 2), b"xx".to_vec()).is_none());
        let out = r.push(author(1), head(1, 1, 2), b"yy".to_vec());
        assert_eq!(
            out.map(|f| f.data),
            Some(b"xxyy".to_vec()),
            "новые кадры перезашедшего не должны считаться устаревшими"
        );
    }

    #[test]
    fn connection_choice_is_the_same_on_both_sides() {
        let small = Id([1u8; 32]);
        let big = Id([2u8; 32]);
        // Соединение, которое набирал меньший, «правильное» с обеих сторон.
        assert!(dialed_by_smaller(small, big, true));
        assert!(dialed_by_smaller(big, small, false));
        // И наоборот — набранное большим неправильное у обоих.
        assert!(!dialed_by_smaller(small, big, false));
        assert!(!dialed_by_smaller(big, small, true));
    }

    #[test]
    fn nonsense_fragment_indices_are_rejected() {
        let mut r = Reassembly::default();
        assert!(
            r.push(author(1), head(1, 5, 3), b"x".to_vec()).is_none(),
            "индекс вне диапазона"
        );
        assert!(
            r.push(author(1), head(1, 0, 0), b"x".to_vec()).is_none(),
            "нулевое число частей"
        );
        assert!(r.pending.is_empty());
    }

    #[test]
    fn codec_survives_the_wire() {
        // Кодек и дорожка делят один байт. Ошибись в маске — и кадр H.264
        // приедет с чужим номером дорожки или с кодеком VP8, то есть чёрным
        // прямоугольником вместо картинки.
        for codec in 0..=CODEC_MASK {
            for track in [
                Track::Audio,
                Track::Video,
                Track::Screen,
                Track::ScreenAudio,
                Track::Music,
            ] {
                let original = Head {
                    track,
                    keyframe: true,
                    codec,
                    channel_tag: [0; 4],
                    seq: 1,
                    part: 0,
                    parts: 1,
                    ts: 0,
                };
                let mut raw = Vec::new();
                original.write(&mut raw);
                assert_eq!(Head::read(&raw), Some(original), "кодек {codec}");
            }
        }
    }

    #[test]
    fn ui_frame_round_trips() {
        let raw = encode_for_ui(Id([9u8; 32]), Track::Audio, true, 5, -42, 77, b"payload");
        let (track, keyframe, codec, ts, data) = decode_from_ui(&raw).unwrap();
        assert_eq!(track, Track::Audio);
        assert!(keyframe);
        assert_eq!(codec, 5, "вебвью нечем настроить декодер без номера кодека");
        assert_eq!(ts, -42);
        assert_eq!(data, b"payload");
        assert_eq!(
            u32::from_le_bytes(raw[43..47].try_into().unwrap()),
            77,
            "номер кадра нужен вебвью, чтобы заметить потерю и вырастить буфер"
        );
    }

    #[test]
    fn short_or_unknown_ui_frame_is_rejected() {
        assert!(decode_from_ui(&[1, 0, 0]).is_err());
        let mut raw = encode_for_ui(Id::ZERO, Track::Video, false, 0, 0, 0, b"x");
        raw[0] = 99;
        assert!(decode_from_ui(&raw).is_err(), "чужая версия формата");
    }
}
