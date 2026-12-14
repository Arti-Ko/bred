<script lang="ts">
  import CameraRecovery from "../components/CameraRecovery.svelte";
  import LinkedDevices from "../components/LinkedDevices.svelte";
  import { session } from '../stores/session.svelte';
  import { prefs } from '../stores/prefs.svelte';
  import { updates } from '../stores/updates.svelte';
  import { news } from '../stores/news.svelte';
  import { report } from '../stores/report.svelte';
  import { governance } from '../stores/governance.svelte';
  import { privacy } from '../stores/privacy.svelte';
  import { call } from '../stores/call.svelte';
  import { devices } from '../stores/devices.svelte';
  import type { DeviceKind } from '../stores/prefs.svelte';
  import { previewUrl } from '../previews';

  /** Своя картинка профиля: человек должен видеть, как его увидят другие. */
  let face = $state<string | null>(null);
  let shown: string | null = null;

  $effect(() => {
    const hash = session.members.find((m) => m.id === session.me)?.avatar;
    if (hash && hash !== shown) {
      shown = hash;
      void previewUrl(hash, session.spaceId).then((url) => (face = url));
    }
    if (!hash) face = null;
  });

  interface Props {
    onclose: () => void;
    /** Открыть зал с играми — он же замок от адекватного режима. */
    onarcade: () => void;
  }

  const { onclose, onarcade }: Props = $props();

  $effect(() => {
    void updates.init();
    void privacy.load();
    void devices.refresh();
  });

  const deviceRows: Array<{ kind: DeviceKind; label: string }> = [
    { kind: 'mic', label: 'микрофон' },
    { kind: 'camera', label: 'камера' },
    { kind: 'speaker', label: 'колонки' },
  ];

  const stageText: Record<string, string> = {
    idle: 'не проверялось',
    checking: 'проверяем…',
    current: 'установлена последняя версия',
    available: 'доступно обновление',
    downloading: 'качаем…',
    ready: 'обновление установлено',
    failed: 'не удалось проверить',
  };
</script>

<svelte:window onkeydown={(event) => event.key === 'Escape' && onclose()} />

<div class="scrim" role="presentation" onclick={onclose}></div>

<div class="panel" role="dialog" aria-label="Настройки" tabindex="-1">
  <header>
    <span>настройки</span>
    <button onclick={onclose}>закрыть ✕</button>
  </header>

  <div class="body">
    <div class="group">связь один на один</div>
    <div class="row">
      <span class="k">моя ссылка</span>
      <button class="act primary" onclick={() => session.copyPersonalLink()}>скопировать</button>
      <span class="hint">
        отправьте её кому угодно — он вставит её командой <b>/войти</b> и напишет вам лично,
        без общих пространств
      </span>
    </div>

        <LinkedDevices />
    <div class="group">профиль</div>
    <div class="row">
      <span class="k">имя</span>
      <span class="v">{session.nick}</span>
      <span class="hint">меняется командой <b>/имя</b></span>
    </div>
    <div class="row">
      <span class="k">картинка</span>
      <div class="avatar">
        {#if face}
          <img src={face} alt="ваша картинка профиля" />
        {:else}
          <span class="none">{session.nick.slice(0, 2)}</span>
        {/if}
        <button class="act" onclick={() => session.setAvatar()}>выбрать…</button>
      </div>
      <span class="hint">png, gif, webp — так вас увидят остальные</span>
    </div>
    <div class="row">
      <span class="k">ключ</span>
      <span class="v selectable">{session.me}</span>
    </div>

    <div class="group">звонки</div>
    {#each deviceRows as row (row.kind)}
      <div class="row">
        <span class="k">{row.label}</span>
        {#if row.kind === 'speaker' && !devices.canPickSpeaker}
          <span class="v">системные</span>
          <span class="hint">эта платформа не даёт выбрать колонки — меняются в настройках системы</span>
        {:else}
          <select
            class="pick"
            aria-label={row.label}
            value={devices.selected(row.kind)}
            onchange={(event) => void call.chooseDevice(row.kind, event.currentTarget.value)}
          >
            <option value="">как в системе</option>
            {#each devices.choices(row.kind) as device (device.id)}
              <option value={device.id}>{device.label}</option>
            {/each}
          </select>
        {/if}
      </div>
    {/each}
    <button class="act" disabled={devices.requesting} onclick={() => devices.reveal()}>
      Проверить камеру и микрофон
    </button>
    {#if devices.canReset}
      <CameraRecovery />
      <button class="act" disabled={devices.requesting} onclick={() => devices.reveal(true)}>
        Сбросить разрешения и запросить заново
      </button>
    {/if}
    <p role="status">{devices.permissionMessage || 'При проверке микрофон и камера включатся на мгновение.'}</p>
    {#if devices.error}
      <div class="row"><span class="k">устройства</span><span class="v">{devices.error}</span></div>
    {/if}
    <div class="row">
      <span class="k">видео</span>
      <button class="act" onclick={() => prefs.toggleColorVideo()}>
        {prefs.colorVideo ? 'в цвете' : 'чёрно-белое'}
      </button>
      <span class="hint">
        по умолчанию монохром — под остальной интерфейс; демонстрация экрана всегда цветная
      </span>
    </div>
    <div class="row">
      <span class="k">громкость</span>
      <span class="hint">
        настраивается по каждому отдельно: правый клик по человеку в звонке
      </span>
    </div>

    <div class="group">уведомления</div>
    <div class="row">
      <span class="k">звук</span>
      <button class="act" onclick={() => prefs.toggleSoundOnMessage()}>
        {prefs.soundOnMessage ? 'включён' : 'выключен'}
      </button>
      <span class="hint">
        короткий сигнал на чужое сообщение: из фона всегда, а при открытом окне — только про
        другие каналы
      </span>
    </div>

    <div class="group">сеть</div>
    <div class="row">
      <span class="k">узел</span>
      <span class="v selectable">{session.endpoint || '—'}</span>
    </div>
    <div class="row">
      <span class="k">состояние</span>
      <span class="v">{session.online ? 'в сети' : 'поднимается'}</span>
    </div>
    <div class="row">
      <span class="k">ретранслятор</span>
      <span class="v selectable">{session.relay ?? 'нет — связь только внутри своей сети'}</span>
    </div>
    <div class="row">
      <span class="k">внешний адрес</span>
      <span class="v selectable">{session.external ?? 'не определён'}</span>
    </div>
    <div class="row">
      <span class="k">соседей на связи</span>
      <span class="v">{session.neighbors}</span>
    </div>

    <div class="group">безопасность</div>
    {#if privacy.info}
      <div class="row">
        <span class="k">скрывать ip</span>
        <button class="act" class:primary={privacy.info.hide_ip} onclick={() => privacy.toggleHideIp()}>
          {privacy.info.hide_ip ? 'вкл' : 'выкл'}
        </button>
        <span class="hint">
          собеседники видят ретранслятор, а не ваш адрес · звук чуть дольше, без интернета связи нет
        </span>
      </div>
      {#if privacy.pendingRestart}
        <div class="notice">
          <b>вступит в силу после перезапуска</b>
          <button class="act primary" onclick={() => updates.restart()}>перезапустить</button>
        </div>
      {/if}
      <div class="row">
        <span class="k">код-пароль</span>
        <span class="v">{privacy.info.passcode ? 'включён' : 'выключен'}</span>
        <span>
          {#if privacy.info.passcode}
            <button class="act" onclick={() => privacy.open('change')}>сменить</button>
            <button class="act" onclick={() => privacy.open('clear')}>убрать</button>
            <button class="act" onclick={() => updates.restart()}>запереть</button>
          {:else}
            <button class="act" onclick={() => privacy.open('set')}>поставить</button>
          {/if}
        </span>
      </div>
      {#if privacy.form}
        <form
          class="notice code"
          onsubmit={(event) => {
            event.preventDefault();
            void privacy.submit();
          }}
        >
          {#if privacy.form !== 'set'}
            <input type="password" bind:value={privacy.current} placeholder="нынешний код" autocomplete="current-password" />
          {/if}
          {#if privacy.form !== 'clear'}
            <input type="password" bind:value={privacy.fresh} placeholder="новый код, от 6 знаков" autocomplete="new-password" />
            <input type="password" bind:value={privacy.repeat} placeholder="ещё раз" autocomplete="new-password" />
            <span>забудете код — переписку на этом устройстве не восстановить</span>
          {/if}
          {#if privacy.error}<b>{privacy.error}</b>{/if}
          <span>
            <button type="button" class="act" onclick={() => privacy.open('')}>отмена</button>
            <button type="submit" class="act primary" disabled={privacy.busy}>
              {privacy.form === 'clear' ? 'убрать код' : 'сохранить'}
            </button>
          </span>
        </form>
      {/if}
      <div class="row">
        <span class="k">база</span>
        <span class="v">зашифрована · ключ {privacy.keyText}</span>
      </div>
      {#if governance.info && !governance.info.direct}
        <div class="row">
          <span class="k">ключ пространства</span>
          <span class="v">№ {governance.info.epoch + 1}</span>
          <span class="hint">
            {governance.canRekey
              ? 'сменить и разложить всем заново — /ключ'
              : governance.legacy
                ? 'в пространствах до 0.8 ключ не меняется'
                : 'меняют администраторы, например когда кого-то исключили'}
          </span>
        </div>
      {/if}
    {/if}

    <div class="group">обновление</div>
    <div class="row">
      <span class="k">версия</span>
      <span class="v">{updates.version || '…'}</span>
      <button class="act" onclick={() => updates.check()} disabled={updates.stage === 'checking'}>
        проверить
      </button>
    </div>

    <div class="row">
      <span class="k">статус</span>
      <span class="v">
        {stageText[updates.stage] ?? updates.stage}
        {#if updates.stage === 'downloading' && updates.progress > 0}
          · {updates.progress}%
        {/if}
      </span>
    </div>

    {#if updates.stage === 'available'}
      <div class="notice">
        <b>версия {updates.next}</b>
        {#if updates.notes}
          <pre class="notes selectable">{updates.notes}</pre>
        {/if}
        <button class="act primary" onclick={() => updates.install()}>установить</button>
      </div>
    {/if}

    {#if updates.stage === 'ready'}
      <div class="notice">
        <b>готово, нужен перезапуск</b>
        <!-- Перезапуск отдельной кнопкой: человек может быть в звонке -->
        <button class="act primary" onclick={() => updates.restart()}>перезапустить</button>
      </div>
    {/if}

    {#if updates.error}
      <div class="row"><span class="k">ошибка</span><span class="v">{updates.error}</span></div>
    {/if}

    <div class="group">помощь</div>
    <div class="row">
      <span class="k">проблема</span>
      <button class="act" onclick={() => report.show()}>сообщить о проблеме</button>
      <span class="hint">описание, фото или видео — разработчику в telegram · /баг</span>
    </div>
    <div class="row">
      <span class="k">выпуски</span>
      <button class="act" onclick={() => { void news.show(); onclose(); }}>обновления бреда</button>
      <span class="hint">что нового в каждой версии · /обновления</span>
    </div>

    <div class="group">оформление</div>
    <div class="row">
      <span class="k">дизайн</span>
      <button class="act" onclick={onarcade}>адекватный дизайн</button>
      <span class="hint">
        {#if prefs.unlocked}
          {prefs.adequate ? 'включён' : 'выключен'} — переключается там же, где открывался
        {:else}
          да, кнопка есть. нет, просто так не включится
        {/if}
      </span>
    </div>
    {#if prefs.unlocked}
      <div class="row">
        <span class="k">режим</span>
        <button class="act" onclick={() => prefs.toggleAdequate()}>
          {prefs.adequate ? 'адекватный' : 'терминал'}
        </button>
        <span class="hint">трофеев: {prefs.trophies.length} из 3</span>
      </div>
    {/if}

    <div class="group">пространство</div>
    <div class="row">
      <span class="k">приглашение</span>
      <button class="act" onclick={() => session.invite()} disabled={!session.spaceId}>
        скопировать ссылку
      </button>
      <span class="hint">
        на 7 дней, без ключа внутри · список и отзыв — <b>/приглашения</b>
      </span>
    </div>
    <div class="row">
      <span class="k">эмодзи</span>
      <span class="hint">
        добавить: <b>/эмодзи имя</b> · стикер: <b>/стикер имя</b>
      </span>
    </div>
  </div>
</div>

<style>
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 80;
    background: rgba(0, 0, 0, 0.55);
  }

  .panel {
    position: fixed;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    z-index: 81;
    width: min(38rem, calc(100vw - 3rem));
    max-height: 80vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-raised);
    border: 1px solid var(--fg-faint);
  }

  header {
    display: flex;
    justify-content: space-between;
    padding: 6px var(--gap-4);
    border-bottom: 1px solid var(--line);
    color: var(--fg-dimmer);
    font-size: var(--text-label);
    letter-spacing: 0.14em;
    text-transform: uppercase;
  }
  header button {
    color: var(--fg-dim);
    font-size: var(--text-xs);
  }
  header button:hover {
    color: var(--fg-hi);
  }

  .body {
    overflow-y: auto;
    padding-bottom: var(--gap-4);
  }

  .row {
    display: grid;
    grid-template-columns: 8rem minmax(0, 1fr) auto;
    gap: var(--gap-4);
    align-items: baseline;
    padding: 4px var(--gap-4);
  }
  .k {
    color: var(--fg-dimmer);
    font-size: var(--text-sm);
  }
  .v {
    color: var(--fg);
    font-size: var(--text-sm);
    word-break: break-all;
  }
  .hint {
    color: var(--fg-faint);
    font-size: var(--text-xs);
    grid-column: 2 / -1;
  }
  .hint b,
  .notice b {
    color: var(--fg);
    font-weight: 400;
  }

  .act {
    border: 1px solid var(--fg-faint);
    color: var(--fg-dim);
    padding: 1px 10px;
    font-size: var(--text-xs);
    transition: color var(--fast) var(--ease), border-color var(--fast) var(--ease);
  }
  .act:hover:not(:disabled) {
    color: var(--fg-hi);
    border-color: var(--fg-dim);
  }
  .act:disabled {
    color: var(--fg-faint);
    cursor: default;
  }
  /* Главное действие — инверсией, как активный элемент везде в системе */
  .act.primary {
    background: var(--inv-bg);
    border-color: var(--inv-bg);
    color: var(--inv-fg);
    font-weight: 700;
  }

  .pick {
    min-width: 0;
    width: 100%;
    padding: 1px 6px;
    border: 1px solid var(--fg-faint);
    background: var(--bg);
    color: var(--fg);
    font: inherit;
    font-size: var(--text-sm);
  }
  .pick:hover,
  .pick:focus {
    outline: none;
    border-color: var(--fg-dim);
  }

  .avatar {
    display: flex;
    align-items: center;
    gap: var(--gap-4);
  }
  .avatar img,
  .avatar .none {
    width: 3rem;
    height: 3rem;
    flex: none;
    border: 1px solid var(--line);
    object-fit: cover;
  }
  .avatar .none {
    display: grid;
    place-items: center;
    color: var(--fg-faint);
    text-transform: uppercase;
  }

  .notice {
    margin: var(--gap-2) var(--gap-4) var(--gap-3);
    padding: var(--gap-3);
    border: 1px solid var(--line);
    display: flex;
    flex-direction: column;
    gap: var(--gap-3);
    align-items: flex-start;
    font-size: var(--text-sm);
    color: var(--fg-dim);
  }

  .code input {
    width: 100%;
    padding: 3px 8px;
    border: 1px solid var(--fg-faint);
    background: var(--bg);
    color: var(--fg);
    font: inherit;
    font-size: var(--text-sm);
  }
  .code input:focus {
    outline: none;
    border-color: var(--fg-dim);
  }

  .notes {
    margin: 0;
    max-height: 8rem;
    overflow-y: auto;
    font-size: var(--text-xs);
    color: var(--fg-dimmer);
    white-space: pre-wrap;
  }
</style>
