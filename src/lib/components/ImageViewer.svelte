<script lang="ts">
  // Картинка на весь экран внутри БРЕДа. Раньше её можно было только
  // сохранить и искать потом в проводнике — посмотреть крупно было негде.

  interface Props {
    src: string;
    name: string;
    size: string;
    onopen: () => void;
    onsave: () => void;
    onreveal: () => void;
    oncopy: () => void;
    onclose: () => void;
  }

  const { src, name, size, onopen, onsave, onreveal, oncopy, onclose }: Props = $props();

  /** Подогнать под окно или показать один к одному. */
  let actual = $state(false);

  function key(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      onclose();
    } else if ((event.ctrlKey || event.metaKey) && (event.code === 'KeyC' || event.key.toLowerCase() === 'c')) {
      event.preventDefault();
      oncopy();
    }
  }
</script>

<svelte:window onkeydown={key} />

<!-- svelte-ignore a11y_click_events_have_key_events -->
<div
  class="iv-backdrop"
  role="dialog"
  aria-modal="true"
  aria-label={name}
  tabindex="-1"
  onclick={onclose}
>
  <header class="iv-bar" onclick={(event) => event.stopPropagation()} role="toolbar" tabindex="-1">
    <span class="iv-name" title={name}>{name}</span>
    <span class="iv-size">{size}</span>
    <span class="iv-spacer"></span>
    <button onclick={() => (actual = !actual)}>{actual ? 'по окну' : '1:1'}</button>
    <button onclick={onopen}>открыть</button>
    <button onclick={oncopy}>копировать</button>
    <button onclick={onsave}>сохранить</button>
    <button onclick={onreveal}>в папке</button>
    <button class="iv-close" onclick={onclose} aria-label="Закрыть">esc ✕</button>
  </header>
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div class="iv-stage" class:iv-actual={actual}>
    <img
      {src}
      alt={name}
      onclick={(event) => {
        event.stopPropagation();
        actual = !actual;
      }}
    />
  </div>
</div>

<style>
  .iv-backdrop {
    position: fixed;
    inset: 0;
    z-index: 900;
    display: flex;
    flex-direction: column;
    background: color-mix(in srgb, var(--bg) 94%, transparent);
    backdrop-filter: blur(6px);
    animation: iv-in var(--fast) var(--ease);
  }
  @keyframes iv-in {
    from {
      opacity: 0;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .iv-backdrop {
      animation: none;
    }
  }
  .iv-bar {
    display: flex;
    align-items: baseline;
    gap: var(--gap-4);
    padding: var(--gap-3) var(--gap-5);
    border-bottom: 1px solid var(--line);
    background: var(--bg-raised);
    font-size: var(--text-sm);
    color: var(--fg-dim);
  }
  .iv-name {
    color: var(--fg-hi);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .iv-size {
    color: var(--fg-dimmer);
    white-space: nowrap;
  }
  .iv-spacer {
    flex: 1;
  }
  .iv-bar button {
    color: var(--fg-dim);
    text-decoration: underline;
    text-underline-offset: 2px;
    white-space: nowrap;
  }
  .iv-bar button:hover,
  .iv-bar button:focus-visible {
    color: var(--fg-hi);
  }
  .iv-close {
    text-decoration: none !important;
    margin-left: var(--gap-3);
  }
  .iv-stage {
    flex: 1;
    min-height: 0;
    display: grid;
    place-items: center;
    padding: var(--gap-5);
    overflow: hidden;
  }
  .iv-stage img {
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
    cursor: zoom-in;
    box-shadow: 0 0 0 1px var(--line);
  }
  .iv-stage.iv-actual {
    overflow: auto;
    place-items: start center;
  }
  .iv-stage.iv-actual img {
    max-width: none;
    max-height: none;
    cursor: zoom-out;
  }
</style>
