<script lang="ts">
  import Avatar from '../adequate/Avatar.svelte';
  import Message from './Message.svelte';
  import { session } from '../stores/session.svelte';
  import { dayStamp } from '../format';

  interface Props {
    /** Своя шапка. В адекватном режиме её рисует каркас — с аватарами и счётчиком. */
    head?: boolean;
    /** Строка поиска по открытому каналу. Пусто — показываем всё. */
    filter?: string;
    /** Аватар автора рядом с сообщением: людей проще узнавать в лицо. */
    avatars?: boolean;
  }
  const { head = true, filter = '', avatars = false }: Props = $props();

  let viewport: HTMLElement | undefined = $state();
  let selectedId = $state<string | null>(null);
  /** Прокручиваем вниз только если пользователь и так был внизу. */
  let pinned = $state(true);

  const messages = $derived(
    filter.trim()
      ? session.messages.filter((message) =>
          message.body.toLowerCase().includes(filter.trim().toLowerCase()),
        )
      : session.messages,
  );

  function onScroll() {
    if (!viewport) return;
    const distance = viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight;
    pinned = distance < 80;

    // Подошли к верхнему краю — тянем предыдущую страницу.
    if (viewport.scrollTop < 120) void loadOlder();
  }

  /**
   * Догрузка вверх с сохранением позиции: без поправки на приросшую высоту
   * содержимое прыгало бы под курсором при каждой подгрузке.
   */
  async function loadOlder() {
    if (!viewport || session.loadingOlder || !session.hasOlder) return;
    const before = viewport.scrollHeight;
    const added = await session.loadOlder();
    if (added > 0) {
      requestAnimationFrame(() => {
        if (viewport) viewport.scrollTop += viewport.scrollHeight - before;
      });
    }
  }

  $effect(() => {
    // Зависимость от длины: перематываем при новых сообщениях, а не при любом рендере.
    messages.length;
    if (pinned && viewport) {
      requestAnimationFrame(() => {
        if (viewport) viewport.scrollTop = viewport.scrollHeight;
      });
    }
  });

  function toggle(id: string) {
    selectedId = selectedId === id ? null : id;
  }

  /** Разделитель дня вставляем, когда дата отличается от предыдущего сообщения. */
  function dayBreak(index: number): string | null {
    const current = dayStamp(messages[index].ts);
    if (index === 0) return current;
    return dayStamp(messages[index - 1].ts) === current ? null : current;
  }
</script>

<main class="pane">
  {#if head}
    <div class="pane-head">
      <span>
        {#if session.channel}
          #{session.channel.name}
        {:else}
          канал не выбран
        {/if}
      </span>
      <b>{session.members.filter((m) => m.online).length} online</b>
    </div>
  {/if}

  <div class="log" bind:this={viewport} onscroll={onScroll} role="listbox" tabindex="-1" aria-label="Лента сообщений">
    {#if session.hasOlder}
      <button class="older" onclick={loadOlder} disabled={session.loadingOlder}>
        {session.loadingOlder ? 'грузим…' : '↑ показать более раннее'}
      </button>
    {/if}

    {#if messages.length === 0}
      <p class="empty">
        {#if session.channel}
          пусто. напишите первое сообщение — оно уйдёт соседям, как только они появятся
        {:else}
          создайте пространство или подключитесь по ссылке — команды внизу кликабельны
        {/if}
      </p>
    {/if}

    {#each messages as message, index (message.id)}
      {@const stamp = dayBreak(index)}
      {#if stamp}
        <div class="day">{stamp}</div>
      {/if}
      <div
        class="line"
        class:with-face={avatars}
        role="option"
        aria-selected={selectedId === message.id}
        tabindex="0"
        onclick={() => toggle(message.id)}
        onkeydown={(event) => event.key === 'Enter' && toggle(message.id)}
      >
        {#if avatars}
          <Avatar id={message.author} nick={message.nick} />
        {/if}
        <Message
          {message}
          mine={session.ownDevices.includes(message.author)}
          selected={selectedId === message.id}
          hoverActions={avatars}
          onreact={(emoji) => session.toggleReaction(message, emoji)}
          onreply={() => (session.replyTo = message)}
          onsave={(hash, name) => session.saveAttachment(hash, name)}
          onopen={(hash, name, reveal) => session.openAttachment(hash, name, reveal)}
          ondelete={() => session.deleteMessage(message.id)}
          onthread={() => session.openThread(message.id)}
        />
      </div>
    {/each}

    <!-- Результаты команд: серым, там же, где человек их набрал -->
    {#each session.visibleNotes as note (note.id)}
      <div class="note">· {note.text}</div>
    {/each}

    {#if session.typing.length > 0}
      <div class="typing">
        {session.typing.join(', ')} печата{session.typing.length > 1 ? 'ют' : 'ет'}<i class="blink"
        ></i>
      </div>
    {/if}
  </div>
</main>

<style>
  /* Строка с аватаром: подсветка при наведении переезжает на неё целиком,
     иначе картинка висела бы рядом с подсвеченным сообщением. */
  .line.with-face {
    display: grid;
    grid-template-columns: 32px minmax(0, 1fr);
    gap: 10px;
    align-items: start;
    margin: 1px 8px;
    padding: 6px 8px;
    border-radius: 8px;
  }
  .line.with-face:hover {
    background: rgba(255, 255, 255, 0.05);
  }
  .line.with-face :global(.msg) {
    margin: 0;
    padding: 0;
    background: none;
  }
  .line.with-face :global(.msg:hover) {
    background: none;
  }

  .log {
    flex: 1;
    overflow-y: auto;
    padding: 10px 0 4px;
  }

  .day {
    color: var(--fg-faint);
    font-size: var(--text-xs);
    padding: 8px 14px 10px;
    letter-spacing: 0.12em;
    overflow: hidden;
    white-space: nowrap;
  }
  .day::after {
    content: ' ──────────────────────────────────────────────────────────────────────';
  }

  .older {
    display: block;
    width: 100%;
    padding: 6px 14px;
    color: var(--fg-dimmer);
    font-size: var(--text-sm);
    text-align: left;
    border-bottom: 1px solid var(--line);
  }
  .older:hover:not(:disabled) {
    color: var(--fg-hi);
    background: var(--bg-raised);
  }

  .empty {
    color: var(--fg-dimmer);
    padding: 16px 14px;
    max-width: 70ch;
    line-height: 1.7;
  }

  .note {
    padding: 3px 14px;
    color: var(--fg-dimmer);
    font-size: var(--text-sm);
    max-width: 82ch;
    word-break: break-word;
  }

  .typing {
    padding: 4px 14px 8px;
    color: var(--fg-dimmer);
    font-size: var(--text-sm);
  }
  .typing i {
    display: inline-block;
    width: 8px;
    height: 13px;
    background: var(--fg-dim);
    vertical-align: -2px;
    margin-left: 5px;
  }
</style>
