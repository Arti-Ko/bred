<script lang="ts">
  import { onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { devices } from '../stores/devices.svelte';
  import { openDevice } from '../media';

  let preview: HTMLVideoElement;
  let active = $state(false);
  let generation = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function close() {
    generation++;
    clearTimeout(timer);
    (preview?.srcObject as MediaStream | null)?.getTracks().forEach(t => t.stop());
    if (preview) preview.srcObject = null;
    active = false;
  }
  onDestroy(close);

  async function recover() {
    if (devices.requesting) return;
    const current = ++generation;
    devices.requesting = true;
    devices.permissionMessage = 'Запрашиваем доступ к камере…';
    try {
      await invoke('reset_media_permissions', { cameraOnly: true });
      if (current !== generation) return;
      const stream = await openDevice('video', {}, devices.selected('camera') || undefined);
      if (current !== generation || document.hidden) {
        stream.getTracks().forEach(t => t.stop());
        return;
      }
      preview.srcObject = stream;
      active = true;
      timer = setTimeout(close, 15000);
      await preview.play();
      if (current !== generation) return;
      devices.permissionMessage = 'Камера работает. Просмотр выключится через 15 секунд.';
      await devices.refresh();
    } catch (e) {
      if (current !== generation) return;
      close();
      devices.permissionMessage = e instanceof DOMException && e.name === 'NotAllowedError'
        ? 'Откройте настройки Windows и разрешите доступ к камере для классических приложений. Затем повторите проверку.'
        : 'Не удалось включить камеру. ' + String(e);
    } finally { devices.requesting = false; }
  }
</script>
<svelte:document onvisibilitychange={() => { if (document.hidden) close(); }}/>
<button class="recovery" disabled={devices.requesting} onclick={() => active ? close() : recover()}>
  {active ? 'Выключить просмотр' : 'Запросить доступ заново и показать камеру'}
</button>
<video hidden={!active} bind:this={preview} muted playsinline aria-label="Проверка камеры"></video>
<button class="recovery" onclick={() => invoke('open_camera_privacy').catch(() => devices.permissionMessage = 'Нажмите Win + R и введите ms-settings:privacy-webcam')}>
  Открыть настройки камеры Windows ↗
</button>
<style>
  .recovery { text-align:left; padding:10px 0; color:inherit; text-decoration:underline; text-underline-offset:4px }
  video { width:100%; max-height:260px; object-fit:contain; background:#000; border-radius:var(--radius,0) }
  video[hidden] { display:none }
</style>
