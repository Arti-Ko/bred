// Форматирование для терминального вида: всё моноширинное, значит ширина
// колонок предсказуема и её стоит держать постоянной.

/** Таймкод вида 14:05:12 — как строка лога. */
export function timecode(ts: number): string {
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** Дата-разделитель ленты. */
export function dayStamp(ts: number): string {
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getDate())}.${pad(d.getMonth() + 1)}.${d.getFullYear()}`;
}

/** «2ч», «1д» — компактно, чтобы влезало в узкую колонку участников. */
export function ago(ts: number): string {
  if (!ts) return '—';
  const seconds = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (seconds < 60) return 'сейчас';
  if (seconds < 3600) return `${Math.floor(seconds / 60)}м`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}ч`;
  return `${Math.floor(seconds / 86400)}д`;
}

/** Разбор тела сообщения на текст и блоки кода по ограждению ```. */
export interface Chunk {
  code: boolean;
  text: string;
}

/** Кусок текста, разобранный на слова и свои эмодзи. */
export interface Token {
  emoji: string | null;
  text: string;
}

/**
 * Имя своего эмодзи или стикера: буквы любого алфавита, цифры, дефис и
 * подчёркивание, до тридцати двух знаков — то же правило, что проверяет ядро.
 *
 * Раньше здесь стояла латиница. Ядро при этом принимало `/стикер котик`
 * и записывало его в набор, а лента не узнавала `:котик:` и показывала голые
 * двоеточия: стикеры с русскими именами не работали никогда.
 */
const NAME = String.raw`[\p{L}\p{N}_-]{1,32}`;
const INLINE = new RegExp(`:(${NAME}):`, 'gu');
const LONE = new RegExp(`^:(${NAME}):$`, 'u');

/** Имя годится для своего эмодзи — то же правило, что в ядре. */
export function validEmojiName(name: string): boolean {
  return LONE.test(`:${name}:`);
}

/**
 * Разбор `:имя:` в тексте. Имена берём из набора пространства: всё, чего в
 * наборе нет, остаётся обычным текстом — иначе двоеточия в коде и во времени
 * превращались бы в дырки.
 */
export function tokenize(text: string, known: Record<string, unknown>): Token[] {
  const out: Token[] = [];
  let last = 0;

  for (const match of text.matchAll(INLINE)) {
    const name = match[1];
    if (!(name in known)) continue;
    if (match.index > last) out.push({ emoji: null, text: text.slice(last, match.index) });
    out.push({ emoji: name, text: match[0] });
    last = match.index + match[0].length;
  }
  if (last < text.length) out.push({ emoji: null, text: text.slice(last) });
  return out;
}

/** Сообщение целиком из одного стикера показывается крупно. */
export function loneSticker(body: string, known: Record<string, { sticker: boolean }>): string | null {
  const trimmed = body.trim();
  const match = LONE.exec(trimmed);
  if (!match) return null;
  const found = known[match[1]];
  return found?.sticker ? match[1] : null;
}

// В старых сообщениях есть только имя, в новых сохраняем ещё и хеш картинки.
export function stickerFile(name: string, hash: string) {
  // Те же обозначения неизвестных размера и формата, что у EmojiAdd в хранилище.
  return { name: 'bred-sticker-' + name, hash, mime: 'image/*', size: 0 };
}

export function messageSticker(
  message: { body: string; deleted: boolean; attachments: { hash: string; name: string; mime: string }[] },
  known: Record<string, { sticker: boolean; hash: string }>,
) {
  if (message.deleted) return null;
  const name = LONE.exec(message.body.trim())?.[1];
  if (!name) return null;
  const [file] = message.attachments;
  if (message.attachments.length === 1 && file.mime === 'image/*' && file.name === stickerFile(name, file.hash).name) {
    return { name, hash: file.hash, attached: true };
  }
  return known[name]?.sticker ? { name, hash: known[name].hash, attached: false } : null;
}

export function voiceNote(message: {
  deleted: boolean; body: string; attachments: { hash: string; name: string; mime: string }[];
}): string | null {
  if (message.deleted || message.body || message.attachments.length !== 1) return null;
  const [file] = message.attachments;
  const ext = /^bred-voice-\d+\.(weba|m4a)$/.exec(file.name)?.[1];
  return ext && file.mime === (ext === 'weba' ? 'audio/webm' : 'audio/mp4') ? file.hash : null;
}

export function roundVideo(message: {
  deleted: boolean; body: string; attachments: { hash: string; name: string; mime: string }[];
}): string | null {
  if (message.deleted || message.body || message.attachments.length !== 1) return null;
  const [file] = message.attachments;
  const ext = /^bred-round-\d+\.(mp4|webm)$/.exec(file.name)?.[1];
  return ext && file.mime === 'video/' + ext ? file.hash : null;
}

export function chunks(body: string): Chunk[] {
  const parts = body.split('```');
  return parts
    .map((text, index) => ({ code: index % 2 === 1, text: index % 2 ? text.replace(/^\n/, '') : text }))
    .filter((chunk) => chunk.text.length > 0);
}
