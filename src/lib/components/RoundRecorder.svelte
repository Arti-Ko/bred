<script lang="ts">
  import { onDestroy } from 'svelte';
  import { api, errorText } from '../ipc';
  import { news } from '../stores/news.svelte';
  import { session } from '../stores/session.svelte';

  import Icon from '../adequate/Icon.svelte';
  import { devices } from '../stores/devices.svelte';
  let voice = $state(false);
  let recording = $state(false);
  let progress = $state(0);
  let audio: HTMLAudioElement;
  let context: AudioContext | undefined;
  let levels = $state<number[]>(Array(35).fill(0));
  const limit = $derived(voice ? 300 : 60);
  const clock = (s: number) => Math.floor(s/60)+':'+String(s%60).padStart(2,'0');

  function meter(media: MediaStream) {
    try {
      context = new AudioContext();
      const analyser = context.createAnalyser();
      analyser.fftSize = 512;
      context.createMediaStreamSource(media).connect(analyser);
      const data = new Uint8Array(analyser.fftSize);
      let last = 0;
      const update = (now: number) => {
        if (now-last > 65) {
          analyser.getByteTimeDomainData(data);
          const peak = data.reduce((v,n) => Math.max(v,Math.abs(n-128)),0);
          levels = [...levels.slice(1),Math.min(1,peak/72)];
          last = now;
        }
        frame = requestAnimationFrame(update);
      };
      frame = requestAnimationFrame(update);
    } catch { /* Запись работает и без индикатора уровня. */ }
  }

  let dialog: HTMLDialogElement;
  let video: HTMLVideoElement;
  let recorder: MediaRecorder | undefined;
  let stream: MediaStream | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;
  let generation = 0;
  let frame = 0;
  let output: MediaStream | undefined;
  let playing = $state(false);
  let seconds = $state(0);
  let clip = $state<Blob | null>(null);
  let busy = $state(false);
  let error = $state('');
  let url = '';
  let target: { space: string; channel: string; thread: string | null; reply: string | null };

  function release() {
    recording = false;
    void context?.close().catch(() => {});
    context = undefined;
    clearInterval(timer);
    cancelAnimationFrame(frame);
    output?.getTracks().forEach(track => track.stop());
    output = undefined;
    stream?.getTracks().forEach(track => track.stop());
    stream = undefined;
    if (video) video.srcObject = null;
  }

  function cancel() {
    generation++;
    if (recorder?.state === 'recording') recorder.stop();
    recorder = undefined;
    release();
    for (const player of [audio, video]) {
      if (player) { player.pause(); player.removeAttribute('src'); player.load(); }
    }
    if (url) URL.revokeObjectURL(url);
    url = '';
    clip = null;
    dialog?.close();
  }
  onDestroy(cancel);

  async function start(audioOnly: boolean) {
    if (news.open || !session.spaceId || !session.channelId) return;
    target = { space: session.spaceId, channel: session.channelId, thread: session.threadRoot, reply: session.replyTo?.id ?? null };
    const current = ++generation;
    voice = audioOnly;
    progress = 0;
    levels = Array(35).fill(0);
    playing = false;
    error = '';
    seconds = 0;
    dialog.showModal();
    try {
      if (!window.MediaRecorder) throw new Error('Запись не поддерживается на этом устройстве');
      const mic = devices.selected('mic');
      const camera = devices.selected('camera');
      const media = await navigator.mediaDevices.getUserMedia({
        audio: mic ? {deviceId:{ideal:mic}} : true,
        video: voice ? false : { ...(camera ? {deviceId:{ideal:camera}} : {facingMode:'user'}), width:480, height:480, frameRate:24 }
      });
      if (current !== generation || document.hidden) {
        media.getTracks().forEach(track => track.stop());
        if (current === generation) cancel();
        return;
      }
      stream = media;
      const formats = voice ? ['audio/mp4','audio/webm;codecs=opus','audio/webm'] : ['video/mp4','video/webm;codecs=vp8,opus','video/webm'];
      const mimeType = formats.find(t => MediaRecorder.isTypeSupported(t));
      if (!mimeType) throw new Error('Нет подходящего формата записи');
      if (voice) {
        output = media;
        meter(media);
      } else {
        video.removeAttribute('src');
        video.controls = false;
        video.muted = true;
        video.srcObject = media;
        await video.play();
        if (current !== generation) return;
        // Записываем только видимую часть кадра, включая маску по краям.
        const canvas = document.createElement('canvas');
        canvas.width = canvas.height = 480;
        const ctx = canvas.getContext('2d');
        if (!ctx || !canvas.captureStream) throw new Error('Нет поддержки записи кружков');
        ctx.fillStyle = '#000';
        ctx.fillRect(0, 0, 480, 480);
        ctx.beginPath();
        ctx.arc(240, 240, 240, 0, 2 * Math.PI);
        ctx.clip();
        const draw = () => {
          const w = video.videoWidth, h = video.videoHeight;
          const side = Math.min(w, h);
          if (side && video.readyState >= 2) ctx.drawImage(video, (w-side)/2, (h-side)/2, side, side, 0, 0, 480, 480);
          frame = requestAnimationFrame(draw);
        };
        draw();
        output = canvas.captureStream(24);
        output.addTrack(media.getAudioTracks()[0]);
      }
      const rec = new MediaRecorder(output, voice ? {mimeType,audioBitsPerSecond:64000} : {mimeType, videoBitsPerSecond:900000});
      recorder = rec;
      const parts: Blob[] = [];
      rec.ondataavailable = event => { if (event.data.size) parts.push(event.data); };
      rec.onerror = () => {
        if (current !== generation) return;
        release();
        error = 'Запись прервалась';
      };
      rec.onstop = () => {
        if (current !== generation) return;
        release();
        if (error) return;
        if (!parts.length) { error = 'Запись пустая'; return; }
        clip = new Blob(parts, { type: mimeType });
        url = URL.createObjectURL(clip);
        const player = voice ? audio : video;
        player.src = url;
        player.muted = false;
        playing = false;
        player.load();
      };
      if (document.hidden) { cancel(); return; }
      rec.start(1000);
      recording = true;
      const since = Date.now();
      timer = setInterval(() => {
        const elapsed = (Date.now() - since) / 1000;
        seconds = Math.min(limit, Math.floor(elapsed));
        progress = Math.min(1, elapsed/limit);
        if (elapsed >= limit) stop();
      }, 200);
    } catch (issue) {
      if (current !== generation) return;
      release();
      error = issue instanceof Error && issue.name === 'NotAllowedError'
        ? (voice ? 'Разрешите доступ к микрофону в настройках.' : 'Разрешите доступ к камере и микрофону в настройках.') : errorText(issue);
    }
  }

  function stop() {
    if (recorder?.state !== 'recording') return;
    recorder.stop();
    release();
  }

  async function send() {
    if (!clip || busy) return;
    busy = true;
    (voice ? audio : video).pause();
    try {
      const ext = voice ? (clip.type.includes('mp4') ? 'm4a' : 'weba') : (clip.type.includes('mp4') ? 'mp4' : 'webm');
      const file = await api.attachBytes((voice ? 'bred-voice-' : 'bred-round-') + Date.now() + '.' + ext, new Uint8Array(await clip.arrayBuffer()));
      if (news.open || target.space !== session.spaceId || target.channel !== session.channelId || target.thread !== session.threadRoot)
        throw new Error('Чат изменился. Вернитесь в исходный чат.');
      await api.sendMessage(target.space, target.channel, '', target.reply, target.thread, [file]);
      if (target.reply === session.replyTo?.id) session.replyTo = null;
      cancel();
    } catch (issue) { error = errorText(issue); }
    finally { busy = false; }
  }
</script>

<svelte:document onvisibilitychange={() => {
  if (!document.hidden || !dialog?.open) return;
  if (recording) stop();
  else if (!recorder && !clip) cancel();
  else { audio.pause(); video.pause(); }
}} />
<button class="round-record movie" disabled={news.open || !session.channelId} title="Записать кружок" aria-label="Записать кружок" onclick={() => start(false)}>
  <Icon name="camera" size={20}/>
</button>
<button class="round-record" disabled={news.open || !session.channelId} title="Голосовое сообщение" aria-label="Голосовое сообщение" onclick={() => start(true)}>
  <Icon name="mic" size={20}/>
</button>
<dialog bind:this={dialog} class="recorder" aria-label={voice ? 'Голосовое сообщение' : 'Кружок'} oncancel={e => { e.preventDefault(); if (!busy) cancel(); }}>
  <header><Icon name={voice ? 'mic' : 'camera'} size={18}/>{voice ? 'Голосовое сообщение' : 'Кружок'}
    <button aria-label="Закрыть" disabled={busy} onclick={cancel}><Icon name="close" size={21}/></button>
  </header>
  <div class="stage" hidden={voice || (!!error && !clip)} style:--angle={progress*360+'deg'}>
    <!-- svelte-ignore a11y_media_has_caption -->
    <video bind:this={video} playsinline onplay={() => playing = true} onpause={() => playing = false}></video>
    {#if clip}
      <button class="play" disabled={busy} aria-label={playing ? 'Пауза' : 'Посмотреть'} onclick={() => playing ? video.pause() : video.play().catch(() => error = 'Не удалось воспроизвести запись')}>
        {playing ? 'Ⅱ' : '▶'}
      </button>
    {/if}
  </div>
  {#if voice && !clip && !error}
    <div class="wave" aria-hidden="true">{#each levels as value}<i style:height={4+value*76+'px'}></i>{/each}</div>
  {/if}
  <audio hidden={!voice || !clip} controls bind:this={audio}></audio>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if clip || recording}
    <div class="clock">{#if recording}<i></i>{/if}{clock(seconds)}{#if recording}<span> / {clock(limit)}</span>{/if}</div>
  {:else if !error}<p>Подключаем {voice ? 'микрофон' : 'камеру'}…</p>{/if}
  <footer>
    <button disabled={busy} onclick={cancel}>{clip ? 'Удалить' : 'Отмена'}</button>
    {#if clip}
      <button class="primary" disabled={busy} onclick={send}>{busy ? 'Отправляем…' : 'Отправить'}<Icon name="send" size={18}/></button>
    {:else if error}
      <button class="primary" onclick={() => {cancel(); void start(voice)}}>Повторить</button>
    {:else}
      <button class="primary" disabled={!recording} onclick={stop}><b></b>Стоп</button>
    {/if}
  </footer>
</dialog>
<style>
  .round-record { display:grid;place-items:center;min-width:32px;min-height:36px;color:inherit }
  .recorder { box-sizing:border-box;margin:auto;width:min(410px,100vw);max-width:100vw;max-height:96dvh;padding:14px 22px 22px;border-radius:26px;border:1px solid var(--line);background:var(--bg-raised,var(--bg));color:var(--fg);font:inherit }
  .recorder::backdrop { background:#000a;backdrop-filter:blur(12px) }
  .recorder [hidden] {display:none}
  header,footer,.recorder button,.wave,.clock { display:flex;align-items:center;justify-content:center;gap:10px }
  header {font-size:16px;font-weight:600;margin-bottom:16px}
  .recorder button { min-height:46px;color:inherit }
  header button { margin-left:auto;width:44px }
  .stage {position:relative;width:min(76vw,46dvh,312px);margin:auto;border-radius:50%;padding:3px;background:conic-gradient(var(--inv-bg) var(--angle),var(--line) 0)}
  video {box-sizing:border-box;display:block;width:100%;aspect-ratio:1;object-fit:cover;border-radius:50%;background:#111;border:4px solid var(--bg-raised,var(--bg))}
  .play {position:absolute;inset:0;margin:auto;border-radius:50%;width:58px;height:58px;background:#0009;color:white!important;font-size:22px}
  .wave {height:96px;gap:4px}
  .wave i { flex:1;max-width:4px;border-radius:4px;background:currentColor }
  audio { width:100% }
  .clock { margin:20px 0;font-size:22px;font-variant-numeric:tabular-nums }
  .clock i {width:9px;height:9px;border-radius:50%;background:currentColor}
  .clock span {color:var(--fg-dim);font-size:15px}
  footer button {flex:1;border:1px solid var(--line);border-radius:24px;font-size:15px}
  footer .primary {background:var(--inv-bg);color:var(--inv-fg);font-weight:600}
  b {width:13px;height:13px;border-radius:3px;background:currentColor}
  :global(.terminal) .recorder,:global(.terminal) footer button {border-radius:0}
  @media(max-width:600px){.recorder{margin:auto auto 0;border-radius:28px 28px 0 0;padding-bottom:calc(20px + env(safe-area-inset-bottom))}}
</style>
