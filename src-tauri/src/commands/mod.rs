//! Команды, доступные фронтенду. Тонкий слой: разбор аргументов, вызов
//! прикладного слоя, перевод ошибок в строку для UI.

use std::sync::Arc;

fn binary_payload(
    body: &tauri::ipc::InvokeBody,
    limit: usize,
) -> Answer<std::borrow::Cow<'_, [u8]>> {
    use std::borrow::Cow;
    use tauri::ipc::InvokeBody;
    match body {
        InvokeBody::Raw(bytes) if bytes.len() <= limit => Ok(Cow::Borrowed(bytes)),
        InvokeBody::Raw(_) => Err("слишком много данных".into()),
        InvokeBody::Json(value) => {
            let encoded = value
                .get("base64")
                .and_then(|v| v.as_str())
                .ok_or("нет двоичных данных")?;
            if encoded.len() > limit.div_ceil(3) * 4 {
                return Err("слишком много данных".into());
            }
            let bytes = data_encoding::BASE64
                .decode(encoded.as_bytes())
                .map_err(|_| "некорректные двоичные данные")?;
            if bytes.len() > limit {
                return Err("слишком много данных".into());
            }
            Ok(Cow::Owned(bytes))
        }
    }
}

use serde::Serialize;
use tauri::State;

use crate::{
    app::App,
    domain::{Attachment, Id, SpaceId},
    store::{ChannelRow, EmojiRow, MemberRow, MessageRow, SpaceRow},
};

/// Ошибки наружу отдаём текстом: UI показывает их в статус-строке как есть.
type Answer<T> = Result<T, String>;

fn fail(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[derive(Serialize)]
pub struct Bootstrap {
    pub me: Id,
    pub nick: String,
    pub endpoint: String,
    pub spaces: Vec<SpaceRow>,
}

#[derive(Serialize)]
pub struct NetStatus {
    pub endpoint: String,
    pub online: bool,
    pub spaces: usize,
    /// Ретранслятор, через который нас видно снаружи. Пусто — беда: связь
    /// останется только внутри своей сети.
    pub relay: Option<String>,
    /// Внешний адрес, каким нас видит интернет.
    pub external: Option<String>,
    /// Живые соседи во всех пространствах.
    pub neighbors: usize,
}

/// Заперто ли приложение код-паролем. Интерфейс спрашивает это первым.
#[tauri::command]
pub fn lock_state(handle: tauri::AppHandle) -> Option<bool> {
    use tauri::Manager;
    if crate::locked() {
        Some(true)
    } else if handle.try_state::<Arc<App>>().is_some() || crate::startup_error().is_some() {
        Some(false)
    } else {
        None
    }
}

#[tauri::command]
pub async fn unlock(handle: tauri::AppHandle, passcode: String) -> Answer<()> {
    crate::unlock(handle, &passcode).await.map_err(fail)
}

#[tauri::command]
pub async fn wipe_locked(handle: tauri::AppHandle) -> Answer<()> {
    crate::wipe_locked(handle).await.map_err(fail)
}

#[tauri::command]
pub fn set_passcode(
    app: State<'_, Arc<App>>,
    current: Option<String>,
    passcode: String,
) -> Answer<crate::app::PrivacyView> {
    app.set_passcode(current.as_deref(), &passcode)
        .map_err(fail)?;
    Ok(app.privacy())
}

#[tauri::command]
pub fn clear_passcode(
    app: State<'_, Arc<App>>,
    current: String,
) -> Answer<crate::app::PrivacyView> {
    app.clear_passcode(&current).map_err(fail)?;
    Ok(app.privacy())
}

#[tauri::command]
pub fn bootstrap(handle: tauri::AppHandle) -> Answer<Bootstrap> {
    use tauri::Manager;

    if crate::locked() {
        return Err("приложение заперто код-паролем".to_string());
    }
    // Ядро могло не подняться — тогда честно отдаём причину, а не молчим.
    let Some(app) = handle.try_state::<Arc<App>>() else {
        return Err(crate::startup_error().unwrap_or_else(|| "ядро не запустилось".to_string()));
    };

    Ok(Bootstrap {
        me: app.me(),
        nick: app.nick(),
        endpoint: app.net.endpoint_id().to_string(),
        spaces: app.spaces().map_err(fail)?,
    })
}

#[tauri::command]
pub fn net_status(app: State<'_, Arc<App>>) -> Answer<NetStatus> {
    Ok(NetStatus {
        endpoint: app.net.endpoint_id().to_string(),
        online: app.net.reachable(),
        spaces: app.ctx.space_list().len(),
        relay: app.net.relay_now(),
        external: app.net.external_now(),
        neighbors: app.net.neighbor_count(),
    })
}

#[tauri::command]
pub fn list_spaces(app: State<'_, Arc<App>>) -> Answer<Vec<SpaceRow>> {
    app.spaces().map_err(fail)
}

#[tauri::command]
pub fn list_channels(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<Vec<ChannelRow>> {
    app.channels(space).map_err(fail)
}

#[tauri::command]
pub fn list_messages(
    app: State<'_, Arc<App>>,
    channel: Id,
    before: Option<u64>,
) -> Answer<Vec<MessageRow>> {
    app.messages(channel, before).map_err(fail)
}

#[tauri::command]
pub fn list_thread(app: State<'_, Arc<App>>, root: Id) -> Answer<Vec<MessageRow>> {
    app.thread(root).map_err(fail)
}

/// Убедиться, что файл есть на диске, и вернуть его адрес.
///
/// Одной командой, а не двумя: иначе интерфейс вставлял адрес в картинку
/// раньше, чем файл успевал скачаться, получал 404 и рисовал битую картинку —
/// а повторить попытку было некому.
#[tauri::command]
pub async fn ensure_attachment(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    hash: Id,
) -> Answer<String> {
    app.download(space, hash).await.map_err(fail)?;
    Ok(app.attachment_url(hash))
}

/// Адрес вложения для показа в ленте. Файл отдаётся схемой `bredfile://`,
/// а не через мост команд: сырой ответ на десятки мегабайт рвал IPC.
#[tauri::command]
pub fn attachment_url(app: State<'_, Arc<App>>, hash: Id) -> Answer<String> {
    Ok(app.attachment_url(hash))
}

/// Сохранить вложение по указанному пути.
#[tauri::command]
pub async fn save_attachment(app: State<'_, Arc<App>>, hash: Id, target: String) -> Answer<()> {
    app.save_attachment(hash, std::path::Path::new(&target))
        .await
        .map_err(fail)
}

#[tauri::command]
pub async fn collect_garbage(app: State<'_, Arc<App>>) -> Answer<u64> {
    app.collect_garbage().await.map_err(fail)
}

#[tauri::command]
pub fn get_message(app: State<'_, Arc<App>>, id: Id) -> Answer<Option<MessageRow>> {
    app.message(id).map_err(fail)
}

#[tauri::command]
pub fn list_members(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<Vec<MemberRow>> {
    app.members(space).map_err(fail)
}

#[tauri::command]
pub async fn create_space(app: State<'_, Arc<App>>, name: String) -> Answer<SpaceId> {
    app.create_space(&name).await.map_err(fail)
}

#[tauri::command]
pub async fn join_space(app: State<'_, Arc<App>>, ticket: String) -> Answer<SpaceId> {
    app.join_space(&ticket).await.map_err(fail)
}

#[tauri::command]
pub async fn leave_space(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<()> {
    app.leave_space(space).await.map_err(fail)
}

/// Открыть личную переписку. Приглашение не нужно.
#[tauri::command]
pub async fn open_direct(app: State<'_, Arc<App>>, peer: Id) -> Answer<SpaceId> {
    app.open_direct(peer).await.map_err(fail)
}

/// Ссылка-визитка для связи один на один.
#[tauri::command]
pub async fn personal_link(app: State<'_, Arc<App>>) -> Answer<String> {
    Ok(app.personal_link().await)
}

#[tauri::command]
pub async fn open_direct_link(app: State<'_, Arc<App>>, link: String) -> Answer<SpaceId> {
    app.open_direct_link(&link).await.map_err(fail)
}

#[tauri::command]
pub fn list_emojis(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<Vec<EmojiRow>> {
    app.emojis(space).map_err(fail)
}

#[tauri::command]
pub async fn add_emoji(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    name: String,
    path: String,
    sticker: bool,
) -> Answer<()> {
    app.add_emoji(space, &name, std::path::Path::new(&path), sticker)
        .await
        .map_err(fail)
}

#[tauri::command]
pub async fn remove_emoji(app: State<'_, Arc<App>>, space: SpaceId, name: String) -> Answer<()> {
    app.remove_emoji(space, &name).await.map_err(fail)
}

#[tauri::command]
pub async fn space_invite(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    options: Option<crate::app::InviteOptions>,
) -> Answer<String> {
    app.invite_with(space, options.unwrap_or_default())
        .await
        .map_err(fail)
}

// ── управление пространством ────────────────────────────────────────────────

#[tauri::command]
pub fn space_governance(
    app: State<'_, Arc<App>>,
    space: SpaceId,
) -> Answer<crate::app::GovernanceView> {
    app.governance(space).map_err(fail)
}

#[tauri::command]
pub fn list_invites(
    app: State<'_, Arc<App>>,
    space: SpaceId,
) -> Answer<Vec<crate::app::InviteView>> {
    app.invites(space).map_err(fail)
}

#[tauri::command]
pub async fn revoke_invite(app: State<'_, Arc<App>>, space: SpaceId, invite: Id) -> Answer<()> {
    app.revoke_invite(space, invite).await.map_err(fail)
}

#[tauri::command]
pub async fn remove_member(app: State<'_, Arc<App>>, space: SpaceId, member: Id) -> Answer<()> {
    app.remove_member(space, member).await.map_err(fail)
}

#[tauri::command]
pub async fn rotate_space_key(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<usize> {
    app.rotate_key(space).await.map_err(fail)
}

#[tauri::command]
pub async fn set_admin(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    member: Id,
    admin: bool,
) -> Answer<()> {
    app.set_admin(space, member, admin).await.map_err(fail)
}

#[tauri::command]
pub fn privacy_info(app: State<'_, Arc<App>>) -> Answer<crate::app::PrivacyView> {
    Ok(app.privacy())
}

#[tauri::command]
pub fn set_hide_ip(app: State<'_, Arc<App>>, hide: bool) -> Answer<crate::app::PrivacyView> {
    app.set_hide_ip(hide).map_err(fail)
}

#[tauri::command]
pub async fn create_channel(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    name: String,
    category: String,
    voice: bool,
) -> Answer<Id> {
    app.create_channel(space, &name, &category, voice)
        .await
        .map_err(fail)
}

#[tauri::command]
pub async fn send_message(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    channel: Id,
    body: String,
    reply_to: Option<Id>,
    thread: Option<Id>,
    attachments: Option<Vec<Attachment>>,
) -> Answer<Id> {
    app.send_message(
        space,
        channel,
        &body,
        reply_to,
        thread,
        attachments.unwrap_or_default(),
    )
    .await
    .map_err(fail)
}

// ── вложения ────────────────────────────────────────────────────────────────

/// Подготовить файл к отправке: посчитать хеш и положить в хранилище вложений.
#[tauri::command]
pub async fn attach_file(app: State<'_, Arc<App>>, path: String) -> Answer<Attachment> {
    app.attach(std::path::Path::new(&path)).await.map_err(fail)
}

/// Прикрепить то, что вставили из буфера обмена: снимок экрана или файл.
///
/// Вебвью отдаёт вставленное содержимым, без пути на диске, а вложение ядро
/// принимает файлом. Поэтому байты кладутся во временную папку под своим
/// именем — по нему же определяется тип, — а после импорта папка стирается:
/// сам файл к этому времени уже скопирован в хранилище вложений.
#[tauri::command]
pub async fn attach_bytes(
    app: State<'_, Arc<App>>,
    request: tauri::ipc::Request<'_>,
) -> Answer<Attachment> {
    let bytes = binary_payload(request.body(), crate::net::blobs::MAX_BLOB as usize)?;
    let name = request
        .headers()
        .get("x-bred-name")
        .and_then(|value| value.to_str().ok())
        .map(pasted_name)
        .unwrap_or_else(|| "вставка".to_string());

    let dir = std::env::temp_dir().join(format!("bred-paste-{:016x}", rand::random::<u64>()));
    let result = async {
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(&name);
        tokio::fs::write(&path, bytes).await?;
        app.attach(&path).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    result.map_err(fail)
}

/// Имя вставленного файла: только последняя часть, без путей и служебных
/// символов. Имя приходит из вебвью — значит, доверять ему как пути нельзя.
fn pasted_name(raw: &str) -> String {
    let decoded = percent_decode(raw);
    let last = decoded
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(120)
        .collect::<String>();
    let trimmed = last.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "вставка".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Разбор `%XX` — имя едет в заголовке, а там допустим только ASCII.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Скачать вложение у того, у кого оно есть. Возвращает путь к файлу.
/// Поставить картинку профиля: годится и PNG, и анимированный GIF.
#[tauri::command]
pub async fn set_avatar(app: State<'_, Arc<App>>, path: String) -> Answer<Attachment> {
    app.set_avatar(std::path::Path::new(&path))
        .await
        .map_err(fail)
}

/// Открыть вложение системной программой (`reveal` — показать в папке).
#[tauri::command]
pub async fn open_attachment(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    hash: Id,
    name: String,
    reveal: bool,
) -> Answer<()> {
    app.open_attachment(space, hash, &name, reveal)
        .await
        .map_err(fail)
}

/// Ctrl+C на вложении: файл (и картинка) — в системный буфер обмена.
#[tauri::command]
pub async fn copy_attachment(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    hash: Id,
    name: String,
) -> Answer<()> {
    app.copy_attachment(space, hash, &name).await.map_err(fail)
}

/// Ctrl+V с файлами или картинкой — читаем системный буфер ядром.
#[tauri::command]
pub async fn paste_attachments(app: State<'_, Arc<App>>) -> Answer<Vec<Attachment>> {
    app.paste_attachments().await.map_err(fail)
}

#[tauri::command]
pub async fn download_attachment(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    hash: Id,
) -> Answer<String> {
    app.download(space, hash).await.map_err(fail)
}

// ── звонки ──────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct CallState {
    pub space: Option<Id>,
    pub channel: Option<Id>,
    pub participants: Vec<Id>,
}

#[tauri::command]
pub async fn join_call(app: State<'_, Arc<App>>, space: SpaceId, channel: Id) -> Answer<()> {
    app.join_call(space, channel).await.map_err(fail)
}

#[tauri::command]
pub async fn leave_call(app: State<'_, Arc<App>>) -> Answer<()> {
    app.inner().leave_call().await.map_err(fail)
}

/// Форма отчёта о проблеме: настроена ли отправка, номер человека, виды проблем.
#[tauri::command]
pub fn report_info(app: State<'_, Arc<App>>) -> Answer<crate::app::ReportInfo> {
    Ok(app.report_info())
}

/// Как уйдут выбранные файлы — или почему не уйдут.
#[tauri::command]
pub fn report_files(paths: Vec<String>) -> Answer<Vec<crate::report::FileInfo>> {
    Ok(paths
        .iter()
        .map(|path| crate::report::inspect(std::path::Path::new(path)))
        .collect())
}

/// Отправить отчёт. `sent_at` — время по часам человека: часовой пояс знает он.
#[tauri::command]
pub async fn send_report(
    app: State<'_, Arc<App>>,
    draft: crate::report::Draft,
    sent_at: String,
) -> Answer<String> {
    app.send_report(draft, sent_at).await.map_err(fail)
}

/// Канал «Обновления БРЕД»: посты, отметка прочитанного, установленная версия.
#[tauri::command]
pub fn news_feed(app: State<'_, Arc<App>>) -> Answer<crate::news::Feed> {
    Ok(app.news.feed())
}

/// Канал открыли — всё в нём прочитано.
#[tauri::command]
pub fn news_read(app: State<'_, Arc<App>>) -> Answer<()> {
    app.news.mark_read().map_err(fail)
}

/// Заглянуть в релизы прямо сейчас, не дожидаясь очередного круга.
#[tauri::command]
pub async fn news_refresh(app: State<'_, Arc<App>>) -> Answer<crate::news::Feed> {
    app.news.refresh().await.map_err(fail)?;
    Ok(app.news.feed())
}

/// Аккаунт и его устройства.
#[tauri::command]
pub async fn offer_link(app: State<'_, Arc<App>>) -> Answer<String> {
    app.offer_link().await.map_err(fail)
}
#[tauri::command]
pub fn pending_link(app: State<'_, Arc<App>>) -> Option<Id> {
    app.net.links.pending()
}
#[tauri::command]
pub fn cancel_link(app: State<'_, Arc<App>>) {
    app.net.links.cancel();
}
#[tauri::command]
pub fn link_code(app: State<'_, Arc<App>>, ticket: String) -> Answer<String> {
    if ticket.len() > 16384 {
        return Err("Ссылка слишком длинная".into());
    }
    Ok(crate::domain::account::LinkTicket::decode(&ticket)
        .map_err(fail)?
        .code(app.me()))
}
#[tauri::command]
pub async fn approve_link(app: State<'_, Arc<App>>, device: Id, code: String) -> Answer<()> {
    app.approve_link(device, &code).await.map_err(fail)
}
#[tauri::command]
pub async fn accept_link(app: State<'_, Arc<App>>, ticket: String) -> Answer<()> {
    app.accept_link(&ticket).await.map_err(fail)
}

#[tauri::command]
pub fn account_info(app: State<'_, Arc<App>>) -> Answer<crate::app::AccountInfo> {
    app.account_info().map_err(fail)
}

/// Позвать в свою комнату: пустой список — всех в пространстве.
/// Отвечает, скольких из позванных видно в сети.
#[tauri::command]
pub async fn ring(app: State<'_, Arc<App>>, to: Vec<Id>) -> Answer<usize> {
    app.inner().ring(to).await.map_err(fail)
}

#[tauri::command]
pub fn call_state(app: State<'_, Arc<App>>) -> Answer<CallState> {
    let active = app.call_state();
    Ok(CallState {
        space: active.map(|(space, _)| space),
        channel: active.map(|(_, channel)| channel),
        participants: app.call_participants(),
    })
}

// ── общий плеер ─────────────────────────────────────────────────────────────

/// Что можно подключить: приложения плюс весь звук системы.
///
/// Асинхронная и в отдельном потоке не для красоты: синхронная команда Tauri
/// исполняется в главном потоке, а система на первый такой запрос показывает
/// диалог разрешения и держит ответ до тех пор, пока человек не нажмёт. В
/// главном потоке это выглядело бы как зависшее окно.
#[tauri::command]
pub async fn music_sources(app: State<'_, Arc<App>>) -> Answer<Vec<crate::player::Source>> {
    let app = app.inner().clone();
    tauri::async_runtime::spawn_blocking(move || app.music_sources())
        .await
        .map_err(|err| format!("опрос источников не завершился: {err}"))?
        .map_err(fail)
}

/// Начать транслировать звук источника на комнату.
///
/// Тоже в отдельном потоке — см. `music_sources`: запуск захвата ждёт системы.
#[tauri::command]
pub async fn music_start(app: State<'_, Arc<App>>, source: String) -> Answer<()> {
    let app = app.inner().clone();
    tauri::async_runtime::spawn_blocking(move || app.music_start(&source))
        .await
        .map_err(|err| format!("запуск захвата не завершился: {err}"))?
        .map_err(fail)
}

#[tauri::command]
pub async fn music_stop(app: State<'_, Arc<App>>) -> Answer<()> {
    app.music_stop().await;
    Ok(())
}

/// Нажатие на пульте — своё или соседа.
#[tauri::command]
pub async fn music_control(
    app: State<'_, Arc<App>>,
    command: crate::net::wire::PlayerCommand,
) -> Answer<()> {
    app.music_control(command).await.map_err(fail)
}

/// Что играет в пространстве прямо сейчас.
#[tauri::command]
pub fn player_state(
    app: State<'_, Arc<App>>,
    space: SpaceId,
) -> Answer<Option<crate::net::wire::PlayerState>> {
    Ok(app.player_state(space))
}

/// Сведённый звук звонка — в вебвью, одним потоком.
///
/// Раньше сюда ехал каждый звуковой кадр каждого собеседника, и вебвью
/// декодировал их сам. Теперь приём, восстановление потерь и сведение — в ядре,
/// а вебвью получает готовые двадцать миллисекунд стерео и только играет их.
#[tauri::command]
pub fn voice_stream(
    app: State<'_, Arc<App>>,
    channel: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Answer<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(crate::audio::PLAYOUT_QUEUE);
    app.audio.set_sink(tx);

    tauri::async_runtime::spawn(async move {
        while let Some(block) = rx.recv().await {
            if channel
                .send(tauri::ipc::InvokeResponseBody::Raw(block))
                .is_err()
            {
                break; // окно закрыли — слушать некому
            }
        }
    });
    Ok(())
}

/// Свой звук: блок отсчётов из захвата вебвью. Кодирует ядро.
///
/// Асинхронная не для красоты: синхронная команда исполняется в главном потоке,
/// а кодирование Opus — пусть миллисекунда, но полсотни раз в секунду рядом с
/// отрисовкой окна.
#[tauri::command]
pub async fn send_pcm(app: State<'_, Arc<App>>, request: tauri::ipc::Request<'_>) -> Answer<()> {
    let bytes = binary_payload(request.body(), 256 * 1024)?;
    if let Err(err) = app.send_pcm(&bytes) {
        tracing::debug!(%err, "блок звука не ушёл");
    }
    Ok(())
}

/// Микрофоны и колонки, которые видит ядро.
#[tauri::command]
pub fn audio_devices() -> crate::audio::device::DeviceList {
    crate::audio::device::list()
}

/// Звук звонка через ядро: микрофон и колонки мимо окна. Ошибка — интерфейс
/// вернётся к звуку через вебвью.
#[tauri::command]
pub async fn native_audio_start(
    app: State<'_, Arc<App>>,
    mic: Option<String>,
    speaker: Option<String>,
) -> Answer<()> {
    let app = app.inner().clone();
    tokio::task::spawn_blocking(move || app.start_native_audio(mic, speaker))
        .await
        .map_err(|err| err.to_string())?
        .map_err(fail)
}

#[tauri::command]
pub async fn native_audio_stop(app: State<'_, Arc<App>>) -> Answer<()> {
    let app = app.inner().clone();
    tokio::task::spawn_blocking(move || app.native_audio.stop())
        .await
        .map_err(|err| err.to_string())
}

#[tauri::command]
pub fn native_audio_mute(app: State<'_, Arc<App>>, muted: bool) -> Answer<()> {
    app.native_audio.set_muted(muted);
    Ok(())
}

/// «Послушать себя» на звуке ядра.
#[tauri::command]
pub fn native_audio_monitor(app: State<'_, Arc<App>>, on: bool) -> Answer<()> {
    app.native_audio.set_monitor(on);
    Ok(())
}

/// Громкость собеседника у себя.
#[tauri::command]
pub fn set_voice_volume(app: State<'_, Arc<App>>, author: Id, gain: f32) -> Answer<()> {
    app.audio.set_volume(author, gain);
    Ok(())
}

/// Попросить собеседника о ключевом кадре: в его картинке у нас дыра.
#[tauri::command]
pub fn request_keyframe(app: State<'_, Arc<App>>, author: Id, track: String) -> Answer<()> {
    let track = match track.as_str() {
        "screen" => crate::net::media::Track::Screen,
        "video" => crate::net::media::Track::Video,
        other => return Err(format!("нет такой дорожки картинки: {other}")),
    };
    app.net
        .media()
        .request_keyframe(author, track)
        .map_err(|err| err.to_string())
}

/// Связь в звонке: своя с каждым и как её видят остальные.
#[tauri::command]
pub fn call_links(app: State<'_, Arc<App>>) -> crate::net::quality::LinkReport {
    app.net.media().link_report()
}

/// Громкость общего плеера у себя.
#[tauri::command]
pub fn set_music_volume(app: State<'_, Arc<App>>, gain: f32) -> Answer<()> {
    app.audio.set_music_volume(gain);
    Ok(())
}

/// Кто в каком голосовом канале — чтобы рисовать состав комнат в списке каналов.
#[tauri::command]
pub fn voice_map(app: State<'_, Arc<App>>, space: SpaceId) -> Answer<Vec<(Id, Id)>> {
    Ok(app.voice_map(space))
}

/// Кадр картинки от интерфейса. Возвращает управление сразу: кодировщик не
/// должен ждать сеть. Асинхронная — чтобы шифрование и раскладка по очередям
/// шли не в главном потоке, где рисуется окно.
#[tauri::command]
pub async fn send_media(app: State<'_, Arc<App>>, request: tauri::ipc::Request<'_>) -> Answer<()> {
    let bytes = binary_payload(request.body(), 8 * 1024 * 1024 + 64)?;
    // Прямо здесь, без задачи: отправка синхронная и быстрая, а задача на
    // каждый кадр — это под сотню задач в секунду с копией кадра в каждой.
    if let Err(err) = app.send_media(&bytes) {
        tracing::debug!(%err, "кадр не ушёл");
    }
    Ok(())
}

/// Подписка на входящие кадры. Байты идут сырыми, без JSON:
/// видео в base64 стоило бы лишней трети трафика и заметного CPU.
#[tauri::command]
pub fn media_stream(
    app: State<'_, Arc<App>>,
    channel: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Answer<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(crate::net::media::SINK_QUEUE);
    app.net.media().set_sink(tx);

    tauri::async_runtime::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if channel
                .send(tauri::ipc::InvokeResponseBody::Raw(frame))
                .is_err()
            {
                break; // окно закрыли — поток больше некому слушать
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn react(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    target: Id,
    emoji: String,
    remove: bool,
) -> Answer<()> {
    app.react(space, target, &emoji, remove).await.map_err(fail)
}

#[tauri::command]
pub async fn edit_message(
    app: State<'_, Arc<App>>,
    space: SpaceId,
    target: Id,
    body: String,
) -> Answer<()> {
    app.edit_message(space, target, &body).await.map_err(fail)
}

#[tauri::command]
pub async fn delete_message(app: State<'_, Arc<App>>, space: SpaceId, target: Id) -> Answer<()> {
    app.delete_message(space, target).await.map_err(fail)
}

#[tauri::command]
pub async fn delete_channel(app: State<'_, Arc<App>>, space: SpaceId, channel: Id) -> Answer<()> {
    app.delete_channel(space, channel).await.map_err(fail)
}

#[tauri::command]
pub async fn set_nick(app: State<'_, Arc<App>>, nick: String) -> Answer<()> {
    app.set_nick(&nick).await.map_err(fail)
}

#[tauri::command]
pub fn mark_read(app: State<'_, Arc<App>>, channel: Id) -> Answer<()> {
    app.mark_read(channel).map_err(fail)
}

#[tauri::command]
pub async fn typing(app: State<'_, Arc<App>>, space: SpaceId, channel: Id) -> Answer<()> {
    app.typing(space, channel).await.map_err(fail)
}

#[tauri::command]
pub fn open_camera_privacy() -> Answer<()> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").ok_or("Не найден каталог Windows")?;
        std::process::Command::new(std::path::PathBuf::from(root).join("explorer.exe"))
            .arg("ms-settings:privacy-webcam")
            .status()
            .map_err(fail)?;
        Ok(())
    }
    #[cfg(not(windows))]
    Err("Доступно только на Windows".into())
}

#[tauri::command]
pub async fn reset_media_permissions(
    window: tauri::WebviewWindow,
    camera_only: Option<bool>,
) -> Answer<()> {
    #[cfg(not(windows))]
    {
        let _ = (window, camera_only);
        Err("Сброс доступен только на Windows".into())
    }
    #[cfg(windows)]
    {
        use webview2_com::{
            Microsoft::Web::WebView2::Win32::*, SetPermissionStateCompletedHandler,
        };
        use windows_core_wv::{Interface, HSTRING};

        if window.label() != "main" {
            return Err("Откройте настройки основного окна".into());
        }
        let origin = window.url().map_err(fail)?.origin().ascii_serialization();
        for kind in [
            COREWEBVIEW2_PERMISSION_KIND_CAMERA,
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        ] {
            if camera_only.unwrap_or(false) && kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE {
                continue;
            }
            let origin = HSTRING::from(origin.as_str());
            let (tx, rx) = tokio::sync::oneshot::channel();
            window
                .with_webview(move |webview| {
                    // COM вызывается на UI-потоке. Завершения ждём вне него.
                    let profile = unsafe {
                        webview
                            .controller()
                            .CoreWebView2()
                            .and_then(|view| view.cast::<ICoreWebView2_13>())
                            .and_then(|view| view.Profile())
                            .and_then(|profile| profile.cast::<ICoreWebView2Profile4>())
                    };
                    let profile = match profile {
                        Ok(profile) => profile,
                        Err(error) => {
                            let _ = tx.send(Err(error.to_string()));
                            return;
                        }
                    };
                    let handler =
                        SetPermissionStateCompletedHandler::create(Box::new(move |result| {
                            let _ = tx.send(result.map_err(|error| error.to_string()));
                            Ok(())
                        }));
                    // При синхронном отказе COM освобождает обработчик и закрывает канал.
                    unsafe {
                        if let Err(error) = profile.SetPermissionState(
                            kind,
                            &origin,
                            COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
                            &handler,
                        ) {
                            tracing::warn!(%error, "WebView2: сброс разрешения не выполнен");
                        }
                    }
                })
                .map_err(fail)?;
            tokio::time::timeout(std::time::Duration::from_secs(10), rx)
                .await
                .map_err(|_| "WebView2 не ответил")?
                .map_err(|_| "WebView2 не принял запрос сброса")??;
        }
        Ok(())
    }
}

#[cfg(test)]
mod paste_tests {
    use super::{binary_payload, pasted_name};

    #[test]
    fn android_and_raw_payloads_preserve_bytes_and_enforce_limits() {
        use tauri::ipc::InvokeBody;
        let raw = vec![0, 1, 128, 255];
        let json = InvokeBody::Json(serde_json::json!({"base64": "AAGA/w=="}));
        for body in [json, InvokeBody::Raw(raw.clone())] {
            assert_eq!(binary_payload(&body, 4).unwrap().as_ref(), raw);
            assert!(binary_payload(&body, 3).is_err());
        }
        for value in [serde_json::json!({"base64":"bad!"}), serde_json::json!({})] {
            assert!(binary_payload(&InvokeBody::Json(value), 8).is_err());
        }
    }

    #[test]
    fn pasted_name_keeps_only_a_harmless_file_name() {
        assert_eq!(
            pasted_name("%D1%81%D0%BD%D0%B8%D0%BC%D0%BE%D0%BA.png"),
            "снимок.png"
        );
        assert_eq!(pasted_name("..%2F..%2Fetc%2Fpasswd"), "passwd");
        assert_eq!(pasted_name("C:%5CUsers%5Cx%5Cdoc.txt"), "doc.txt");
        assert_eq!(pasted_name(".hidden"), "hidden");
        assert_eq!(pasted_name(""), "вставка");
        assert_eq!(pasted_name("%2E%2E"), "вставка");
        assert_eq!(pasted_name("%ZZbad%"), "%ZZbad%");
    }
}
