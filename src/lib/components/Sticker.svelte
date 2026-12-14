<script lang="ts">
  import { session } from '../stores/session.svelte';
  import { previewUrl } from '../previews';

  const { name, hash }: { name: string; hash: string } = $props();
  const glyph = $derived(session.emojiMap[name]?.hash === hash ? session.glyphs[name] : '');
  let failed = $state(false);
  let retry = $state(0);
  let fallback = $state('');
  const src = $derived(fallback || (retry ? '' : glyph));

  $effect(() => {
    const space = session.spaceId;
    const id = hash;
    const attempt = retry;
    const url = glyph;
    failed = false;
    fallback = '';
    if (!space || !id || (url && !attempt)) return;
    let active = true;
    void previewUrl(id, space, attempt > 0).then(result => {
      if (!active) return;
      if (result) fallback = attempt ? result + '?retry=' + attempt : result;
      else failed = true;
    });
    return () => { active = false; };
  });
</script>

{#if failed}
  <button onclick={() => retry++}>Загрузить стикер «{name}» ещё раз</button>
{:else if src}
  <img class="sticker" {src} alt={name} onerror={() => failed = true} />
{:else}
  <span role="status">Загрузка стикера…</span>
{/if}

<style>
  .sticker {
    display: block;
    margin: 6px 0 2px;
    max-width: min(100%, 11rem);
    max-height: 11rem;
    object-fit: contain;
  }
</style>
