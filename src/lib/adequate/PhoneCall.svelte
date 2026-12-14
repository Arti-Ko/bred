<script lang="ts">
  import { onMount } from 'svelte';
  import { call } from '../stores/call.svelte';
  import { session } from '../stores/session.svelte';
  import { prefs } from '../stores/prefs.svelte';
  import Icon from './Icon.svelte';
  import Avatar from './Avatar.svelte';

  const { minimize }: { minimize: () => void } = $props();
  let panel = $state<'people' | 'sound' | null>(null);
  let pinned = $state('');
  let second = $state(Date.now());
  let busy = $state(false);
  const elapsed = $derived(Math.max(0, Math.floor((second - call.startedAt) / 1000)));
  const clock = $derived(String(Math.floor(elapsed / 60)).padStart(2,'0') + ':' + String(elapsed % 60).padStart(2,'0'));
  const peers = $derived(call.participants.filter(p => p.id !== session.me).map(p => p.id));
  const ids = $derived([...peers, session.me]);
  const speaker = $derived(peers.find(id => call.speaking(id)));
  const main = $derived(ids.includes(pinned) ? pinned : speaker || peers[0] || session.me);
  const title = $derived(session.channels.find(c => c.id === call.channel)?.name ?? session.spaces.find(s => s.id === call.space)?.name ?? 'Звонок');
  function nick(id: string) {
    return id === session.me ? session.nick : session.members.find(m => m.id === id)?.nick ?? id.slice(0,8);
  }
  onMount(() => {
    const timer = window.setInterval(() => second = Date.now(), 1000);
    return () => clearInterval(timer);
  });
  async function camera() {
    busy = true;
    try { await call.toggleCamera(); } finally { busy = false; }
  }
</script>

<section class="talk" class:mono={!prefs.colorVideo} class:terminal={!prefs.adequate} aria-label="Звонок">
  <header>
    <button aria-label="Свернуть звонок" onclick={minimize}><Icon name="back" size={23}/></button>
    <div><b># {title}</b><small>{clock} · в комнате {ids.length}</small></div>
    <button aria-label="Участники звонка" onclick={() => panel='people'}><Icon name="people" size={22}/></button>
  </header>
  {#if call.screenOn}<button class="sharing-stop" onclick={()=>call.toggleScreen()}>Остановить показ экрана</button>{/if}
  {#if call.sharingMusic}<button class="sharing-stop" onclick={()=>call.stopMusic()}>Остановить трансляцию музыки</button>{/if}
  {#if call.status}<div class="notice" role="status">{call.status}</div>{/if}
  {#if call.screens.length}
    <div class="shares">
      {#each call.screens as id (id)}
        <canvas aria-label={'Экран ' + nick(id)} {@attach node => {
          call.attachCanvas(id,node,'screen');
          return () => call.attachCanvas(id,null,'screen');
        }}></canvas>
      {/each}
    </div>
  {/if}
  <div class="stage" class:sharing={call.screens.length>0}>
    {#each ids as id (id)}
      {@const self = id === session.me}
      {@const speaking = self ? call.speakingSelf : call.speaking(id)}
      <button class="tile" class:focus={main===id} class:speaking
        aria-pressed={pinned===id} aria-label={'Закрепить · ' + nick(id)}
        onclick={()=>pinned=pinned===id?'':id}>
        <span class="portrait">
          {#if prefs.adequate}<Avatar {id} nick={nick(id)} size="lg"/>
          {:else}@{nick(id).split(/\s+/).slice(0,2).map(x=>x[0]).join('').toUpperCase()}{/if}
        </span>
        {#if self}
          {#if call.camOn && call.stream}
            <!-- svelte-ignore a11y_media_has_caption -->
            <video muted autoplay playsinline {@attach node => {
              node.srcObject=call.stream;
              return () => {node.srcObject=null;};
            }}></video>
          {/if}
        {:else}
          <canvas {@attach node => {
            call.attachCanvas(id,node,'video');
            return () => call.attachCanvas(id,null,'video');
          }}></canvas>
        {/if}
        <span class="name">{nick(id)}{self?' · вы':''}</span>
        {#if main===id}
          <small>{#if speaking}<span class="meter"><i></i><i></i><i></i><i></i><i></i></span> говорит
          {:else if self && call.micMuted}Микрофон выключен
          {:else if !peers.length}Ожидаем участников
          {:else if pinned===id}Закреплено
          {:else}В звонке{/if}</small>
        {:else if self || speaking}
          <span class="mic"><Icon name={self && call.micMuted?'mic-off':'mic'} size={17}/></span>
        {/if}
      </button>
    {/each}
  </div>
  <footer>
    <button aria-pressed={call.micMuted} onclick={()=>call.toggleMic()}><span><Icon name={call.micMuted?'mic-off':'mic'} size={23}/></span>{call.micMuted?'Включить':'Микрофон'}</button>
    <button aria-pressed={call.camOn} disabled={busy} onclick={camera}><span><Icon name="camera" size={24}/></span>{call.camOn?'Без видео':'Камера'}</button>
    <button onclick={()=>panel='sound'}><span><Icon name="speaker" size={23}/></span>Громкость</button>
    <button class="end" onclick={()=>call.leave()}><span><Icon name="phone" size={23}/></span>Завершить</button>
  </footer>
  {#if !prefs.adequate}<div class="bar"><b>— ЗВОНОК —</b> {session.nick} · {call.micMuted?'mute':'mic on'}</div>{/if}
  {#if panel}
    <button class="veil" aria-label="Закрыть панель" onclick={()=>panel=null}></button>
    <div class="options">
      <header><b>{panel==='sound'?'Громкость':'Участники'}</b><button aria-label="Закрыть" onclick={()=>panel=null}><Icon name="close"/></button></header>
      {#if panel==='people'}
        {#each ids as id (id)}<p>{nick(id)}{id===session.me?' · вы':''}</p>{/each}
        <button onclick={async()=>{panel=null;call.status=await call.ring();}}>Позвать всех</button>
      {:else}
        {#each peers as id (id)}
          <label>{nick(id)} · {Math.round(call.volume(id)*100)}%
            <input type="range" min="0" max="4" step="0.05" value={call.volume(id)} oninput={e=>call.setVolume(id,Number(e.currentTarget.value))}/>
          </label>
        {:else}<p>Регуляторы появятся, когда кто-нибудь войдёт.</p>{/each}
      {/if}
    </div>
  {/if}
</section>

<style>
  .talk{position:absolute;inset:0;display:flex;flex-direction:column;background:var(--bg);z-index:40;overflow:auto}
  header,footer,.bar{display:flex;align-items:center;justify-content:space-between;flex:none}
  header{padding:7px 10px;border-bottom:1px solid var(--line);text-align:center}
  header div,.name{min-width:0;max-width:95%;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
  header button,.options button{min-width:46px;min-height:48px;display:grid;place-items:center}
  small{display:block;color:var(--fg-dim);font-size:12px}
  header small{font-family:var(--mono)}
  .stage{flex:1;min-height:300px;display:flex;flex-wrap:wrap;align-content:stretch;gap:10px;padding:0 16px;overflow:auto}
  .stage .tile{position:relative;display:flex;flex-flow:column;justify-content:center;align-items:center;gap:9px;flex:1 0 42%;min-width:0;height:120px;background:#161616;border-radius:18px;border:1px solid var(--line);overflow:hidden;font-size:13px;font-weight:600}
  .stage .focus{flex-basis:100%;order:-1;height:calc(100% - 130px);min-height:220px;border:none;background:radial-gradient(ellipse,#1c1c1c,transparent 71%);font-size:22px}
  .stage .focus:only-child{height:100%}
  .portrait{display:grid;place-items:center}
  .focus .portrait{margin:27px 0;border-radius:50%;box-shadow:0 0 0 11px #181818,0 0 0 12px #ffffff38,0 0 0 25px #151515,0 0 0 26px #ffffff18}
  .focus .portrait :global(.av){width:clamp(84px,15dvh,132px);height:clamp(84px,15dvh,132px);font-size:36px;border-radius:50%}
  .mic{position:absolute;right:9px;top:10px}
  .speaking:not(.focus){border-color:var(--fg)}
  .meter{display:inline-flex;align-items:center;gap:3px;vertical-align:middle}
  i{height:10px;width:2px;background:white;animation:level .55s infinite alternate}
  i:nth-child(even){height:18px;animation-delay:-.4s}
  @keyframes level{to{transform:scaleY(.35)}}
  @media(prefers-reduced-motion:reduce){i{animation:none}}
  canvas,video{position:absolute;inset:0;width:100%;height:100%;object-fit:contain;pointer-events:none}
  video,canvas:global([data-live]){background:var(--bg)}
  .name,small{position:relative}
  .tile:has(video,canvas:global([data-live])) .name{position:absolute;bottom:5px;background:#000b;padding:2px 6px;font-size:13px}
  .tile:has(video,canvas:global([data-live])) small{display:none}
  .shares{flex:1 0 30%;min-height:160px;display:flex;overflow:auto}
  .shares canvas{position:static;flex:none}
  .sharing{min-height:120px;flex-wrap:nowrap;flex:none}
  .sharing .tile{min-height:120px;height:120px;flex-basis:45%;font-size:13px}
  .sharing .portrait{margin:0;box-shadow:none}
  .sharing .portrait :global(.av){width:40px;height:40px;font-size:14px}
  footer{padding:22px 4px;justify-content:space-around}
  footer button{display:grid;place-items:center;gap:8px;font-size:11px;width:25%}
  footer span{display:grid;place-items:center;width:56px;height:56px;border-radius:50%;background:#222}
  footer [aria-pressed=true] span,.end span,.bar{background:var(--inv-bg);color:var(--inv-fg)}
  .end :global(svg){transform:rotate(135deg)}
  .mono .tile video,.mono .tile canvas{filter:grayscale(1)}

  .terminal .tile,.terminal footer span{border-radius:0}
  .terminal .focus{background:none}
  .terminal .portrait{border:1px dashed #666;border-radius:0;box-shadow:none;padding:10px}
  .terminal .focus .portrait{padding:20px 34px;font-size:32px}
  .terminal .name{font-size:14px}
  .bar{font:11px var(--mono);padding-right:10px}
  .bar b{background:var(--bg);color:var(--fg);padding:7px 12px}
  .veil{position:absolute;inset:0;background:#000a}
  .options{position:absolute;bottom:0;width:100%;background:var(--bg-raised);padding:16px;max-height:80%;overflow:auto}
  input{display:block;width:100%;height:44px;accent-color:var(--fg)}
  .notice{font-size:13px;padding:8px 16px;overflow-wrap:anywhere}
</style>