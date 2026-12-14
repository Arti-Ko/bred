<script lang="ts">
  import { session } from '../stores/session.svelte';
  import { previewUrl } from '../previews';
  const { hash, audio = false }: { hash: string; audio?: boolean } = $props();
  let retry = $state(0);
  let failed = $state(false);
  let video = $state<HTMLVideoElement>();
  let playing = $state(false);
  const clip = $derived(previewUrl(hash, session.spaceId, retry > 0));
</script>
{#await clip}
  <span>Загрузка…</span>
{:then url}
  {#if url && !failed}
    {#if audio}
      <audio controls preload="metadata" src={url} aria-label="Голосовое сообщение" onerror={() => failed = true}></audio>
    {:else}
    <!-- svelte-ignore a11y_media_has_caption -->
    <video bind:this={video} src={url} playsinline preload="metadata" aria-label="Видеосообщение"
      onplay={() => playing = true} onpause={() => playing = false} onerror={() => failed = true}></video>
    <button onclick={() => playing ? video?.pause() : video?.play().catch(() => failed = true)}>
      {playing ? 'Ⅱ Пауза' : '▶ Воспроизвести'}
    </button>
    {/if}
  {:else}
    <button onclick={() => { failed = false; retry++; }}>Повторить загрузку</button>
    <button onclick={() => session.saveAttachment(hash, audio ? 'voice' : 'video')}>Сохранить</button>
  {/if}
{/await}
<style>
  audio { display:block;width:min(270px,100%);max-width:100%;height:44px }
  video { display:block;width:min(220px,100%);aspect-ratio:1;object-fit:cover;clip-path:circle(50%);background:#111 }
</style>
