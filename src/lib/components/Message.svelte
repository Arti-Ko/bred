<script lang="ts">
  import type { MessageRow } from '../ipc';
  import { chunks, loneSticker, timecode, tokenize } from '../format';
  import { session } from '../stores/session.svelte';
  import { governance } from '../stores/governance.svelte';
  import { AUTO_FETCH_LIMIT, isViewable, previewUrl } from '../previews';
  import EmojiPicker from './EmojiPicker.svelte';
  import ImageViewer from './ImageViewer.svelte';

  interface Props {
    message: MessageRow;
    mine: boolean;
    selected: boolean;
    /**
     * Показывать действия всплывающей панелью при наведении, а не строкой под
     * сообщением. Так они устроены в адекватном режиме: терминал открывает их
     * кликом, потому что там нет мыши как основного способа работы.
     */
    hoverActions?: boolean;
    onreact: (emoji: string) => void;
    onreply: () => void;
    onthread: () => void;
    onsave: (hash: string, name: string) => void;
    /** Открыть системной программой; `reveal` — показать в папке. */
    onopen: (hash: string, name: string, reveal: boolean) => void;
    ondelete: () => void;
  }

  const {
    message,
    mine,
    selected,
    hoverActions = false,
    onreact,
    onreply,
    onthread,
    onsave,
    onopen,
    ondelete,
  }: Props = $props();

  /** Над каким вложением мышь или фокус — его и копирует Ctrl/Cmd+C. */
  let hot = $state<{ hash: string; name: string } | null>(null);

  function copyKey(event: KeyboardEvent): void {
    if (!hot || viewing) return;
    const combo = (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey;
    if (!combo || (event.code !== 'KeyC' && event.key.toLowerCase() !== 'c')) return;
    // Выделенный текст копируем как текст — это его Ctrl+C, не файла.
    if (window.getSelection()?.toString()) return;
    event.preventDefault();
    void session.copyAttachment(hot.hash, hot.name);
  }

  /** Какая картинка открыта на весь экран. */
  let viewing = $state<string | null>(null);
  const viewed = $derived(message.attachments.find((file) => file.hash === viewing));

  /** Ссылки на превью: подтягиваются по мере появления файлов на диске. */
  let previews = $state<Record<string, string>>({});
  /** Что уже запрашивали. Вне реактивности: иначе эффект будит сам себя. */
  const asked = new Set<string>();
  let reactionPicker = $state(false);

  const emojiMap = $derived(session.emojiMap);

  /** «1 ответ», «2 ответа», «5 ответов» — иначе подпись режет глаз. */
  function replies(count: number): string {
    const tail = count % 100;
    if (tail >= 11 && tail <= 14) return 'ответов';
    switch (count % 10) {
      case 1:
        return 'ответ';
      case 2:
      case 3:
      case 4:
        return 'ответа';
      default:
        return 'ответов';
    }
  }
  const sticker = $derived(loneSticker(message.body, emojiMap));

  /** Картинки своих эмодзи — общие на всё приложение, собирает их сессия. */
  const glyphs = $derived(session.glyphs);

  /** Своя реакция вида `:имя:` — картинкой, если она есть в наборе. */
  function reactionGlyph(emoji: string): string | null {
    const name = /^:(.+):$/.exec(emoji)?.[1];
    return name ? (glyphs[name] ?? null) : null;
  }

  $effect(() => {
    for (const file of message.attachments) {
      // Не ждём флага «уже на диске»: previewUrl сам заберёт файл у того,
      // у кого он есть. Но и одной неудачей не ограничиваемся: спрашиваем
      // заново, когда файл оказался на диске. Раньше после трёх неудачных
      // попыток картинка навсегда оставалась плашкой «скачать» — даже когда
      // файл потом доехал. Это и было «скриншот приходит файлом».
      const ask = `${file.hash}:${file.local}`;
      if (isViewable(file) && !asked.has(ask)) {
        asked.add(ask);
        void previewUrl(file.hash, session.spaceId).then((url) => {
          if (url) previews = { ...previews, [file.hash]: url };
        });
      }
    }
  });
  const parts = $derived(chunks(message.body));

  /** Размер в человеческом виде: колонка узкая, байты в ней бесполезны. */
  function size(bytes: number): string {
    if (bytes < 1024) return `${bytes} Б`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} КБ`;
    return `${(bytes / 1024 / 1024).toFixed(1)} МБ`;
  }
</script>

<svelte:window onkeydown={copyKey} />

{#if viewed && previews[viewed.hash]}
  <ImageViewer
    src={previews[viewed.hash]}
    name={viewed.name}
    size={size(viewed.size)}
    onopen={() => onopen(viewed.hash, viewed.name, false)}
    oncopy={() => session.copyAttachment(viewed.hash, viewed.name)}
    onsave={() => onsave(viewed.hash, viewed.name)}
    onreveal={() => onopen(viewed.hash, viewed.name, true)}
    onclose={() => (viewing = null)}
  />
{/if}

<article class="msg" class:selected class:mine>
  <div class="head">
    <span class="who">{message.nick}</span>
    {#if mine}<span class="tag">вы</span>{/if}
    {#if message.edited}<span class="mark">изменено</span>{/if}
    <time>{timecode(message.ts)}</time>
  </div>

  {#if message.reply_preview}
    <div class="quote">
      <b>│</b>
      {message.reply_preview.nick}: {message.reply_preview.body.slice(0, 120)}
    </div>
  {/if}

  {#if message.deleted}
    <div class="deleted">· сообщение удалено ·</div>
  {:else if sticker}
    {#if glyphs[sticker]}
      <img class="sticker" src={glyphs[sticker]} alt=":{sticker}:" />
    {:else}
      <!-- Картинка ещё едет от того, у кого она есть: место под стикер
           держим сразу, иначе вместо него мелькали голые двоеточия. -->
      <div class="sticker pending" title=":{sticker}:">:{sticker}:</div>
    {/if}
  {:else}
    {#each parts as part (part.text)}
      {#if part.code}
        <pre class="selectable">{part.text}</pre>
      {:else}
        <div class="text selectable">
          {#each tokenize(part.text, emojiMap) as token (token.text + token.emoji)}
            {#if token.emoji && glyphs[token.emoji]}
              <img class="inline-emoji" src={glyphs[token.emoji]} alt={token.text} title={token.text} />
            {:else}{token.text}{/if}
          {/each}
        </div>
      {/if}
    {/each}
  {/if}

  {#each message.attachments as file (file.hash)}
    {#if previews[file.hash]}
      <figure
        class="shot"
        onmouseenter={() => (hot = { hash: file.hash, name: file.name })}
        onmouseleave={() => (hot = null)}
        onfocusin={() => (hot = { hash: file.hash, name: file.name })}
        onfocusout={() => (hot = null)}
      >
        <button
          class="shot-open"
          title="Открыть крупно"
          onclick={(event) => {
            event.stopPropagation();
            viewing = file.hash;
          }}
        >
          <img src={previews[file.hash]} alt={file.name} loading="lazy" />
        </button>
        <figcaption>
          <span class="nm">{file.name} · {size(file.size)}</span>
          <button
            onclick={(event) => {
              event.stopPropagation();
              onsave(file.hash, file.name);
            }}>сохранить</button
          >
        </figcaption>
      </figure>
    {:else if isViewable(file) && !file.local && file.size <= AUTO_FETCH_LIMIT}
      <div class="file loading">
        <span class="glyph">▢</span>
        <span class="name">{file.name}</span>
        <span class="meta">картинка загружается… · {size(file.size)}</span>
      </div>
    {:else}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="file"
      class:ready={file.local}
      onmouseenter={() => (hot = { hash: file.hash, name: file.name })}
      onmouseleave={() => (hot = null)}
      onfocusin={() => (hot = { hash: file.hash, name: file.name })}
      onfocusout={() => (hot = null)}
    >
      <span class="glyph">{file.local ? '▣' : '▢'}</span>
      <span class="name">{file.name}</span>
      <span class="meta">{size(file.size)}</span>
      <button
        title={file.local ? 'Открыть программой по умолчанию' : 'Скачать и открыть'}
        onclick={(event) => {
          event.stopPropagation();
          onopen(file.hash, file.name, false);
        }}>открыть</button
      >
      <button
        onclick={(event) => {
          event.stopPropagation();
          onopen(file.hash, file.name, true);
        }}>в папке</button
      >
      <button
        onclick={(event) => {
          event.stopPropagation();
          onsave(file.hash, file.name);
        }}>сохранить</button
      >
    </div>
    {/if}
  {/each}

  <div class="foot">
    {#each message.reactions as reaction (reaction.emoji)}
      <button
        class="rx"
        class:on={reaction.mine}
        onclick={(event) => {
          event.stopPropagation();
          onreact(reaction.emoji);
        }}
      >
        {#if reactionGlyph(reaction.emoji)}
          <img class="rx-glyph" src={reactionGlyph(reaction.emoji)} alt={reaction.emoji} />
        {:else}
          {reaction.emoji}
        {/if}
        {reaction.count}
      </button>
    {/each}

    {#if selected || hoverActions}
      <div class="tools">
      <div class="picker-anchor">
        <button
          class="rx"
          onclick={(event) => {
            event.stopPropagation();
            reactionPicker = !reactionPicker;
          }}>＋ реакция</button
        >
        {#if reactionPicker}
          <EmojiPicker
            onpick={(emoji) => {
              reactionPicker = false;
              onreact(emoji);
            }}
            onclose={() => (reactionPicker = false)}
          />
        {/if}
      </div>
      <button
        class="rx"
        onclick={(event) => {
          event.stopPropagation();
          onreply();
        }}>ответить</button
      >
      <!-- Чужое удаляет модератор; сообщения владельца не трогает никто, кроме него -->
      {#if !message.deleted && (mine || (governance.canModerate && message.author !== governance.info?.owner))}
        <button
          class="rx"
          onclick={(event) => {
            event.stopPropagation();
            ondelete();
          }}>удалить</button
        >
      {/if}
      </div>
    {/if}

    {#if message.thread_replies > 0 || selected}
      <button
        class="thread"
        onclick={(event) => {
          event.stopPropagation();
          onthread();
        }}
      >
        {#if hoverActions}
          {message.thread_replies > 0
            ? `${message.thread_replies} ${replies(message.thread_replies)} в ветке`
            : 'Обсудить веткой'}
        {:else}
          └─ ветка{message.thread_replies > 0 ? ` · ${message.thread_replies}` : ' · начать'}
        {/if}
      </button>
    {/if}
  </div>
</article>

<style>
  /* В терминале панель действий не существует как объект: кнопки просто стоят
     в строке. `display: contents` и означает «меня нет, есть только дети». */
  .tools {
    display: contents;
  }

  .msg {
    padding: 5px 14px 6px;
    border-left: 2px solid transparent;
    outline: none;
  }
  .msg:hover {
    background: var(--bg-raised);
    border-left-color: var(--fg-faint);
  }
  /* Выделение — инверсией рамки, а не цветом: палитры тут нет */
  .msg.selected {
    background: var(--bg-raised);
    border-left-color: var(--fg);
  }

  .head {
    display: flex;
    align-items: baseline;
    gap: 9px;
    flex-wrap: wrap;
  }
  .who {
    color: var(--fg-hi);
    font-weight: 700;
  }
  .tag {
    background: var(--fg-dim);
    color: var(--bg);
    font-size: 10.5px;
    padding: 0 5px;
    letter-spacing: 0.06em;
  }
  .mark {
    color: var(--fg-faint);
    font-size: var(--text-xs);
  }
  time {
    margin-left: auto;
    color: var(--fg-faint);
    font-size: var(--text-xs);
  }

  .text {
    color: var(--fg);
    max-width: 82ch;
    padding-top: 2px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .deleted {
    color: var(--fg-faint);
    padding-top: 2px;
  }

  /* Свой эмодзи занимает строку текста и не ломает межстрочный ритм */
  .inline-emoji {
    height: 1.25em;
    width: auto;
    vertical-align: -0.25em;
    object-fit: contain;
  }

  .sticker {
    display: block;
    margin: 6px 0 2px;
    max-width: 11rem;
    max-height: 11rem;
    object-fit: contain;
  }
  .sticker.pending {
    display: grid;
    place-items: center;
    width: 7rem;
    height: 7rem;
    border: 1px dashed var(--fg-faint);
    color: var(--fg-faint);
    font-size: var(--text-xs);
    overflow: hidden;
    animation: sticker-wait 1.4s ease-in-out infinite alternate;
  }
  @keyframes sticker-wait {
    to {
      opacity: 0.45;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .sticker.pending {
      animation: none;
    }
  }
  .rx-glyph {
    width: 1.1em;
    height: 1.1em;
    vertical-align: -0.2em;
    object-fit: contain;
  }

  .quote {
    color: var(--fg-dimmer);
    font-size: var(--text-sm);
    border-left: 1px solid var(--fg-faint);
    padding: 1px 0 1px 9px;
    margin: 3px 0 4px;
  }
  .quote b {
    color: var(--fg-dim);
    font-weight: 400;
  }

  pre {
    margin: 7px 0 3px;
    border: 1px solid var(--line);
    padding: 8px 12px;
    font-size: var(--text-sm);
    line-height: 1.6;
    overflow-x: auto;
    max-width: 76ch;
    background: var(--bg-raised);
    color: var(--fg);
  }

  .foot {
    display: flex;
    gap: 7px;
    margin-top: 6px;
    flex-wrap: wrap;
    align-items: center;
    min-height: 0;
  }
  .foot:empty {
    display: none;
  }

  .picker-anchor {
    position: relative;
  }

  .rx {
    border: 1px solid var(--fg-faint);
    color: var(--fg-dim);
    font-size: var(--text-xs);
    padding: 1px 8px;
    letter-spacing: 0.04em;
    transition: color var(--fast) var(--ease), border-color var(--fast) var(--ease);
  }
  .rx:hover {
    border-color: var(--fg-dim);
    color: var(--fg-hi);
  }
  .rx :global(.emoji) {
    filter: grayscale(1);
  }
  .rx.on {
    background: var(--inv-bg);
    border-color: var(--inv-bg);
    color: var(--inv-fg);
    font-weight: 700;
  }

  .thread {
    color: var(--fg-dim);
    font-size: var(--text-sm);
  }
  .thread:hover {
    color: var(--fg-hi);
    text-decoration: underline;
    text-underline-offset: 3px;
  }

  .shot {
    margin: 7px 0 3px;
    max-width: min(28rem, 100%);
    border: 1px solid var(--line);
    background: var(--bg-raised);
  }
  .shot-open {
    display: block;
    width: 100%;
    padding: 0;
    cursor: zoom-in;
  }
  .shot-open:focus-visible {
    outline: 1px solid var(--fg-hi);
    outline-offset: -1px;
  }
  .shot img {
    display: block;
    width: 100%;
    height: auto;
    max-height: 22rem;
    object-fit: contain;
    /* Картинки тоже монохромные — иначе они выбиваются из всей системы */
    filter: grayscale(1) contrast(1.03);
  }
  .shot img:hover {
    filter: none;
  }
  .shot figcaption {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--gap-3);
    padding: 3px 8px;
    border-top: 1px solid var(--line);
    color: var(--fg-dimmer);
    font-size: var(--text-xs);
  }
  .shot figcaption .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .shot figcaption button {
    color: var(--fg-dim);
    text-decoration: underline;
    text-underline-offset: 2px;
    white-space: nowrap;
    flex: none;
  }
  .shot figcaption button:hover {
    color: var(--fg-hi);
  }

  .file {
    display: flex;
    align-items: baseline;
    gap: var(--gap-3);
    margin-top: 7px;
    padding: 4px 10px;
    width: min(34rem, 100%);
    border: 1px solid var(--line);
    background: var(--bg-raised);
    color: var(--fg-dim);
    font-size: var(--text-sm);
  }
  /* Картинка ещё едет: плашка тише обычной и без кнопок — нажимать нечего, ядро тянет само */
  .file.loading {
    opacity: 0.7;
  }
  .file:hover {
    border-color: var(--fg-dim);
  }
  .file button {
    color: var(--fg-dim);
    text-decoration: underline;
    text-underline-offset: 2px;
    white-space: nowrap;
    flex: none;
  }
  .file button:hover {
    color: var(--fg-hi);
  }
  /* Уже скачанный файл помечен заливкой глифа, а не цветом */
  .file.ready .glyph {
    color: var(--fg-hi);
  }
  .file .name {
    flex: 1;
    color: var(--fg);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .file .meta {
    color: var(--fg-faint);
    font-size: var(--text-xs);
    white-space: nowrap;
  }
</style>
