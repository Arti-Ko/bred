// Демонстрационный режим для скриншотов документации.
//
// Подменяет мост в ядро заранее заготовленными данными и поднимает **те же**
// компоненты, что и настоящее приложение. Это честные снимки интерфейса, просто
// переписка в них вымышленная.
//
// В сборку приложения не попадает: точка входа только у demo.html.

type Args = Record<string, unknown>;

const id = (seed: string): string => (seed + 'x'.repeat(52)).slice(0, 52);

const ME = id('kaneu');
const SPACE = id('orbita');
const CHANNEL = id('obshiy');

const MEMBERS = [
  { id: id('marina'), nick: 'марина ковач', avatar: null, dh: id('dhm'), online: true, last_seen: 0, role: 'admin' },
  { id: id('timur'), nick: 'тимур лаас', avatar: null, dh: id('dht'), online: true, last_seen: 0, role: 'member' },
  { id: id('anya'), nick: 'аня со', avatar: null, dh: id('dha'), online: true, last_seen: 0, role: 'member' },
  { id: ME, nick: 'kaneu', avatar: null, dh: id('dhk'), online: true, last_seen: 0, role: 'owner' },
  { id: id('vlad'), nick: 'влад пе', avatar: null, dh: null, online: false, last_seen: Date.now() - 7_200_000, role: 'member' },
  { id: id('yulia'), nick: 'юля ким', avatar: null, dh: null, online: false, last_seen: Date.now() - 86_400_000, role: 'member' },
];

const INVITES = [
  {
    id: id('inv1'),
    author: ME,
    author_nick: 'kaneu',
    created: Date.now() - 3_600_000,
    expires: Date.now() + 6 * 86_400_000,
    uses: 0,
    used: 3,
    revoked: false,
    live: true,
    mine: true,
  },
  {
    id: id('inv2'),
    author: id('marina'),
    author_nick: 'марина ковач',
    created: Date.now() - 2 * 86_400_000,
    expires: Date.now() + 3_600_000 * 5,
    uses: 1,
    used: 0,
    revoked: false,
    live: true,
    mine: false,
  },
];

let privacy = { hide_ip: false, active: false, passcode: false, key_storage: 'file' };

const CHANNELS = [
  { id: CHANNEL, space: SPACE, name: 'общий-канал', category: 'общее', voice: false, unread: 0 },
  { id: id('links'), space: SPACE, name: 'ссылки', category: 'общее', voice: false, unread: 0 },
  { id: id('memes'), space: SPACE, name: 'мемы', category: 'общее', voice: false, unread: 12 },
  { id: id('render'), space: SPACE, name: 'рендерер', category: 'разработка', voice: false, unread: 0 },
  { id: id('bugs'), space: SPACE, name: 'баги', category: 'разработка', voice: false, unread: 3 },
  { id: id('standup'), space: SPACE, name: 'стендап', category: 'голос', voice: true, unread: 0 },
];

/** Канал обновлений — те же тексты, что лежат в release-notes. */
const NEWS = [
  {
    "version": "0.7.1",
    "title": "Канал обновлений и отчёты о проблемах 0.7.1",
    "body": "📣 **Канал «Обновления БРЕД».** Теперь он есть у всех, первым в списке каналов. Как только выходит новая версия, сюда приходит её описание — вот как это, — а установить её можно прямо из поста.\n\n🐞 **Сообщить о проблеме.** Настройки → «Сообщить о проблеме» (или команда `/баг`): выберите, что не так, опишите и прикрепите фото или видео. Отчёт сразу уходит разработчику, а вы получаете его номер.\n\n🧾 **Журнал работы — одной галочкой.** К отчёту можно приложить журнал последних минут: без него сетевые проблемы почти не разобрать. Переписка и ключи туда не попадают никогда.\n\n🔢 **Ваш номер.** У каждого теперь есть короткий номер — его видно в форме отчёта, по нему ищутся все ваши обращения.",
    "published": 1791050000000
  },
  {
    "version": "0.7.0",
    "title": "Обновление звонков 0.7",
    "body": "🎧 **Звук как в Дискорде.** Голос теперь кодируется Opus 1.6 на 64 кбит/с — вдвое чище, чем раньше. Потерянные по дороге кусочки речи восстанавливаются по соседним пакетам, а не выпадают щелчками.\n\n🔁 **Комнаты больше не протухают.** Зашёл в комнату, где друг сидит уже час, — соединяет сразу, перезаходить не нужно. После сна ноутбука и смены Wi-Fi звонок восстанавливается сам.\n\n📶 **Стабильнее связь.** Убрали фоновую суету, из-за которой звук заикался посреди разговора.\n\n📞 **Позвать друзей.** Кнопка «позвать всех» в звонке: у друзей звонит звонок с вашим именем и кнопкой «Подключиться».\n\n🖥 **Демонстрация экрана целиком.** Чужой экран больше не обрезается и не уезжает под ленту, а камера включается, не обрывая показ.\n\n😺 **Стикеры работают.** С русскими именами, отправляются одним нажатием, добавляются прямо из выбора эмодзи.\n\n⚔️ **Гундир вернулся.** Двумерный бой с настоящим мувсетом, парированием и HUD как в Dark Souls 3.\n\n📱 **Заготовки на будущее:** мобильная версия и аккаунты на несколько устройств.",
    "published": 1791011098000
  }
];

const base = Date.now() - 3_600_000;
const message = (
  seed: string,
  author: number,
  body: string,
  extra: Partial<Record<string, unknown>> = {},
) => ({
  id: id(seed),
  channel: CHANNEL,
  author: MEMBERS[author].id,
  nick: MEMBERS[author].nick,
  body,
  ts: base,
  lamport: 1,
  edited: false,
  deleted: false,
  reply_to: null,
  reply_preview: null,
  thread: null,
  thread_replies: 0,
  reactions: [],
  attachments: [],
  ...extra,
});

const MESSAGES = [
  message('m1', 0, 'Ребят, кто трогал новый рендерер? На 4К он ест 40% CPU в простое — вентилятор взлетает буквально от пустого окна.', { ts: base }),
  message('m2', 1, 'Воспроизводится. Тикер не засыпает при потере фокуса — крутит кадры в фон.\n```\nwindow.addEventListener(\'blur\',  () => ticker.pause())\nwindow.addEventListener(\'focus\', () => ticker.resume())\n```', { ts: base + 90_000, lamport: 2 }),
  message('m3', 0, 'То есть это однострочник? Го в отдельную ветку — я соберу и померяю на своём железе.', {
    ts: base + 180_000,
    lamport: 3,
    reply_to: id('m2'),
    reply_preview: { author: MEMBERS[1].id, nick: 'тимур лаас', body: 'Тикер не засыпает при потере фокуса…' },
    reactions: [
      { emoji: '🔥', count: 4, mine: true },
      { emoji: '👀', count: 2, mine: false },
    ],
    thread_replies: 7,
  }),
  message('m4', 2, 'Скрин профайлера до фикса, чтобы было с чем сравнивать:', {
    ts: base + 540_000,
    lamport: 4,
    attachments: [
      { hash: id('shot'), name: 'profiler-idle.png', size: 421_888, mime: 'image/png', local: true },
    ],
  }),
  message('m5', 3, 'Собрал с фиксом — в простое ноль процентов. Заливаю в релизы.', { ts: base + 700_000, lamport: 5 }),
];

const SPACES = [
  { id: SPACE, name: 'Орбита', unread: 15, direct: null },
  { id: id('design'), name: 'Дизайн-цех', unread: 0, direct: null },
  { id: id('dmtimur'), name: 'тимур лаас', unread: 2, direct: MEMBERS[1].id },
];

/** Ответы в ветке третьего сообщения — для снимков и для проверки вёрстки. */
const THREAD = [
  MESSAGES[2],
  message('t1', 1, 'Собрал на своей: в простое 3% вместо сорока. Тикер и правда крутился.', {
    ts: base + 200_000,
    lamport: 10,
  }),
  message('t2', 2, 'У меня 4К-монитор, проверю вечером на нём — там было хуже всего.', {
    ts: base + 260_000,
    lamport: 11,
  }),
  message('t3', 0, 'Тогда я заливаю фикс в ветку, а замеры добьём после.', {
    ts: base + 320_000,
    lamport: 12,
  }),
];

const HANDLERS: Record<string, (args: Args) => unknown> = {
  bootstrap: () => ({
    me: ME,
    nick: 'kaneu',
    endpoint: 'f6658d724d2988119ff99fe1b68531e9a00d44bc42238cec7646986ddbcda0e7',
    spaces: SPACES,
  }),
  net_status: () => ({ endpoint: 'f6658d724d2988…', online: true, spaces: 2 }),
  list_spaces: () => SPACES,
  list_channels: () => CHANNELS.map((channel, index) => ({
    ...channel,
    preview: [MESSAGES[4].body, 'Ссылка на сборку в закрепе', 'Смотрите, что нашёл', 'Тикер теперь засыпает при потере фокуса', 'Проверю на Windows', ''][index],
    last_ts: base + 700_000 - index * 120_000,
  })),
  list_messages: (args) => (args.before ? [] : MESSAGES),
  // Ветка у третьего сообщения: снимки должны показывать её с содержимым,
  // а не пустой колонкой.
  list_thread: () => THREAD,
  list_members: () => MEMBERS,
  list_emojis: () => [],
  voice_map: () => [
    [MEMBERS[0].id, id('standup')],
    [MEMBERS[1].id, id('standup')],
  ],
  news_feed: () => ({ posts: NEWS, read: '0.7.0', current: '0.7.0' }),
  news_read: () => null,
  news_refresh: () => ({ posts: NEWS, read: '0.7.1', current: '0.7.0' }),
  report_info: () => ({
    configured: true,
    number: '4829-1305',
    kinds: [
      { code: 'audio', label: 'Звук' },
      { code: 'video', label: 'Видео и демонстрация' },
      { code: 'network', label: 'Связь и подключение' },
      { code: 'messages', label: 'Сообщения и история' },
      { code: 'files', label: 'Файлы, стикеры, эмодзи' },
      { code: 'ui', label: 'Интерфейс' },
      { code: 'games', label: 'Игры' },
      { code: 'crash', label: 'Вылет или зависание' },
      { code: 'idea', label: 'Предложение' },
      { code: 'other', label: 'Другое' },
    ],
  }),
  call_state: () => ({
    space: SPACE,
    channel: id('standup'),
    participants: [ME, MEMBERS[0].id, MEMBERS[1].id],
  }),
  call_links: () => {
    const [marina, timur] = [MEMBERS[0].id, MEMBERS[1].id];
    return {
      mine: [
        { peer: marina, rtt_ms: 38, relay: false, loss: 0 },
        { peer: timur, rtt_ms: 312, relay: true, loss: 6 },
      ],
      others: [
        { from: marina, age_ms: 400, links: [{ peer: ME, rtt_ms: 41, relay: false, loss: 0 }, { peer: timur, rtt_ms: 341, relay: true, loss: 6 }] },
        { from: timur, age_ms: 700, links: [{ peer: ME, rtt_ms: 305, relay: true, loss: 7 }, { peer: marina, rtt_ms: 338, relay: true, loss: 9 }] },
      ],
    };
  },
  get_message: () => null,
  mark_read: () => null,
  join_call: () => null,
  leave_call: () => null,
  typing: () => null,
  media_stream: () => null,
  send_media: () => null,
  collect_garbage: () => 0,
  attachment_url: () => fakeScreenshotUrl(),
  personal_link: () => 'bred://hello/nfxwc3tjnzxxg5dbmvsa…',
  space_invite: () => 'bred://invite/nfxwc3tjnzxxg5dbmvsa4ycqmrsgu3tmnzzga…',
  space_governance: () => ({ role: 'owner', owner: ME, founded: true, direct: false, epoch: 2, can_moderate: true }),
  list_invites: () => INVITES,
  revoke_invite: () => null,
  remove_member: () => null,
  rotate_space_key: () => 4,
  set_admin: () => null,
  lock_state: () => new URLSearchParams(location.search).has('locked'),
  unlock: () => null,
  wipe_locked: () => null,
  privacy_info: () => privacy,
  set_hide_ip: (args) => (privacy = { ...privacy, hide_ip: Boolean(args.hide) }),
  set_passcode: () => (privacy = { ...privacy, passcode: true }),
  clear_passcode: () => (privacy = { ...privacy, passcode: false }),
  'plugin:app|version': () => '0.1.5',
  'plugin:event|listen': () => 1,
  'plugin:event|unlisten': () => null,
  'plugin:notification|is_permission_granted': () => false,
  'plugin:notification|request_permission': () => 'denied',
};


let cachedShot: string | null = null;

/** Рисуем правдоподобный «скрин профайлера», чтобы превью было настоящим. */
function fakeScreenshotUrl(): string {
  cachedShot ??= fakeScreenshot();
  return cachedShot;
}

function fakeScreenshot(): string {
  const canvas = document.createElement('canvas');
  canvas.width = 720;
  canvas.height = 300;
  const ctx = canvas.getContext('2d')!;

  ctx.fillStyle = '#0d0d0d';
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.strokeStyle = '#242424';
  for (let y = 40; y < 300; y += 40) {
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(720, y);
    ctx.stroke();
  }

  ctx.fillStyle = '#e9e9e9';
  for (let x = 0; x < 720; x += 9) {
    const h = 40 + Math.abs(Math.sin(x / 46)) * 170 + (x % 27);
    ctx.fillRect(x, 300 - h, 6, h);
  }

  ctx.fillStyle = '#8b8b8b';
  ctx.font = '14px monospace';
  ctx.fillText('CPU · idle · 4K', 16, 26);

  return canvas.toDataURL('image/png');
}

// Стенд — не приложение: окон, обновлений и полного экрана здесь нет.
(window as unknown as Record<string, unknown>).__BRED_DEMO__ = true;

// Мост в ядро: те же имена команд, что и в настоящем приложении.
(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
  invoke: async (cmd: string, args: Args = {}) => HANDLERS[cmd]?.(args) ?? null,
  transformCallback: (callback: (payload: unknown) => void) => {
    const name = `_demo_${Math.random().toString(36).slice(2)}`;
    (window as unknown as Record<string, unknown>)[name] = callback;
    return name;
  },
};

void import('./main').then(async () => {
  // Режим снимка задаётся якорем:
  //   #call        — панель звонка
  //   #адекватный  — второе оформление интерфейса
  //   #зал         — зал с играми, он же замок от него
  //   #крестики | #шашки | #гундир — сразу нужная игра
  const mode = decodeURIComponent(location.hash.slice(1));

  if (mode === 'call') {
    const { session } = await import('./lib/stores/session.svelte');
    await new Promise((r) => setTimeout(r, 600));
    const voice = session.channels.find((c) => c.voice);
    if (voice) await session.joinVoice(voice.id, true);
    return;
  }

  if (mode === 'адекватный') {
    // Включаем сам режим, а не только оформление: снимок должен показывать тот
    // каркас, который человек увидит, выиграв в зале.
    const { prefs } = await import('./lib/stores/prefs.svelte');
    prefs.trophies = ['шашки'];
    prefs.adequate = true;
    document.documentElement.dataset.skin = 'adequate';
    return;
  }

  const rooms = ['зал', 'крестики', 'шашки', 'гундир'];
  if (rooms.includes(mode)) {
    const { mount } = await import('svelte');
    const Arcade = (await import('./lib/games/Arcade.svelte')).default;
    mount(Arcade, {
      target: document.body,
      props: { onclose: () => undefined, start: mode as 'зал' },
    });
  }
});
