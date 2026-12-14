<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { api, errorText, type AccountInfo } from '../ipc';
  import { session } from '../stores/session.svelte';
  import { native } from '../platform';

  let info = $state<AccountInfo>();
  let ticket = $state('');
  let input = $state('');
  let pending = $state<string | null>(null);
  let code = $state('');
  let status = $state('');
  let busy = $state(false);
  let receiving = $state(false);
  let closed = false;
  let timer: ReturnType<typeof setTimeout>;
  let until = 0;

  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true;
    status = '';
    try { await action(); }
    catch (error) { status = errorText(error); }
    finally { busy = false; }
  }

  onMount(() => { if (native) void run(async () => { info = await api.accountInfo(); }); });
  onDestroy(() => {
    closed = true;
    clearTimeout(timer);
    if (ticket) void invoke('cancel_link').catch(() => {});
  });

  async function cancel() {
    clearTimeout(timer);
    ticket = '';
    pending = null;
    code = '';
    await invoke('cancel_link');
  }

  async function poll(offer: string) {
    if (!offer || closed || offer !== ticket) return;
    try {
      if (Date.now() >= until) {
        await cancel();
        status = 'Срок ссылки истёк';
        return;
      }
      const device = await invoke<string | null>('pending_link');
      if (offer !== ticket || closed) return;
      if (pending !== device) code = '';
      pending = device;
      timer = setTimeout(() => void poll(offer), 1200);
    } catch (issue) { status = errorText(issue); }
  }

  async function create() {
    ticket = await invoke<string>('offer_link');
    if (closed) return cancel();
    until = Date.now() + 600000;
    void poll(ticket);
  }

  async function approve() {
    await invoke('approve_link', { device: pending, code });
    clearTimeout(timer);
    ticket = '';
    pending = null;
    code = '';
    status = 'Доступ подтверждён. Проверьте синхронизацию на новом устройстве.';
    info = await api.accountInfo();
    session.ownDevices = info.devices.map(item => item.device);
  }

  async function receive() {
    const link = input.trim();
    const pin = await invoke<string>('link_code', { ticket: link });
    receiving = true;
    input = '';
    status = 'Введите на основном устройстве код ' + pin + ' в течение двух минут.';
    try {
      await invoke('accept_link', { ticket: link });
      window.location.reload();
    } finally { receiving = false; }
  }
</script>

{#if native}
  <section class="links">
    <strong>Мои устройства</strong>
    {#each info?.devices ?? [] as item (item.device)}
      <span>{item.name} · {item.device.slice(0,8)}{item.device === info?.device ? ' · это устройство' : ''}</span>
    {/each}
    {#if info?.primary && !receiving}
      {#if ticket}
        <p>Откройте настройки Бреда на своём новом устройстве и вставьте ссылку. Она действует 10 минут. Никому её не пересылайте.</p>
        <textarea readonly aria-label="Одноразовая ссылка" value={ticket} onclick={e => e.currentTarget.select()}></textarea>
        <button onclick={() => run(async () => { await navigator.clipboard.writeText(ticket); status = 'Ссылка скопирована'; })}>Скопировать ссылку</button>
        {#if pending}
          <label>Код с нового устройства
            <input autocomplete="off" inputmode="numeric" maxlength="8" bind:value={code} />
          </label>
          <p>Устройство получит профиль, ключи текущих пространств и личных чатов. Оно сможет читать историю.</p>
          <button disabled={busy || !/^\d{8}$/.test(code)} onclick={() => run(approve)}>Подтвердить доступ</button>
        {/if}
        <button disabled={busy} onclick={() => run(cancel)}>Отменить привязку</button>
      {:else}
        <button disabled={busy} onclick={() => run(create)}>Добавить устройство</button>
        {#if !session.spaces.length && info.devices.length === 1}
          <label>Подключиться к своему аккаунту
            <textarea placeholder="Ссылка с вашего основного устройства" bind:value={input}></textarea>
          </label>
          <button disabled={busy || !input.trim()} onclick={() => run(receive)}>Запросить привязку</button>
        {/if}
      {/if}
    {/if}
    {#if status}<p role="status">{status}</p>{/if}
  </section>
{/if}
<style>
  .links { display:grid; gap:10px; min-width:0; margin:14px 0; overflow-wrap:anywhere; }
  textarea, input, button { display:block; padding:10px; background:var(--bg); color:var(--fg); border:1px solid var(--line); border-radius:8px; max-width:100%; }
  textarea, input { width:100%; margin-top:6px; font-size:16px; }
  button:disabled { opacity:.5 }
  button:hover { background:var(--bg-raised) }
  [role=status] { font-weight:600; user-select:text }
</style>
