<script lang="ts">
  import { onMount } from 'svelte';
  import { session } from '../stores/session.svelte';
  import { call } from '../stores/call.svelte';
  import { news } from '../stores/news.svelte';
  import { errorText } from '../ipc';
  import type { Kind } from './kinds';
  import Icon from './Icon.svelte';
  import Avatar from './Avatar.svelte';
  import Members from './Members.svelte';
  import ThreadPane from './ThreadPane.svelte';
  import Composer from './Composer.svelte';
  import Feed from '../components/Feed.svelte';
  import NewsPage from '../components/NewsPage.svelte';
  import PhoneCall from './PhoneCall.svelte';
  import { prefs } from '../stores/prefs.svelte';
  let minimized = $state(false);
  let chooseCall = $state(false);
  const showingCall = $derived(call.active && !minimized);
  $effect(() => {
    if (!call.active) minimized = false;
  });
  import LinkedDevices from '../components/LinkedDevices.svelte';
  import './phone.css';

  const { open, settings, arcade, modal }: {
    open: (kind: Kind) => void; settings: () => void; arcade: () => void; modal: boolean;
  } = $props();
  const tabs = [
    { title: 'Каналы', icon: 'hash' },
    { title: 'Личные', icon: 'chat' },
    { title: 'Звонки', icon: 'phone' },
    { title: 'Профиль', icon: 'person' }
  ] as const;
  type Page = 'list' | 'chat' | 'members' | 'news';
  let tab = $state(0);
  let page = $state<Page>('list');
  let sheet = $state<'spaces' | 'new' | null>(null);
  let query = $state('');
  let search = $state(false);
  let loading = $state(false);
  let room = $state('');
  let previous = $state<Page>('list');
  const direct = $derived(!!session.space?.direct);
  const title = $derived(direct ? session.space?.name : session.channel?.name);
  const online = $derived(session.members.filter(m => m.online).length);
  const channels = $derived(session.channels.filter(c => c.voice === (tab === 2) && matches(c.name, c.preview ?? '', c.category)));
  const directs = $derived(session.directs.filter(d => matches(d.name)));
  const unread = $derived(session.directs.reduce((sum,d) => sum + d.unread, 0));
  const drafts = new Map<string,string>();
  function matches(...parts: string[]) {
    return parts.join(' ').toLowerCase().includes(query.trim().toLowerCase());
  }
  function time(ts:number) {
    const d = new Date(ts);
    return d.toDateString() === new Date().toDateString()
      ? d.toLocaleTimeString('ru', {hour:'2-digit', minute:'2-digit'})
      : d.toLocaleDateString('ru', {day:'numeric', month:'short'});
  }
  function reset() { query = ''; search = false; sheet = null; }
  function back() {
    if (showingCall) { minimized=true; return; }
    if (chooseCall) { chooseCall=false; return; }
    if (sheet) { sheet = null; return; }
    if (search) { reset(); return; }
    if (session.threadRoot) { session.closeThread(); return; }
    if (page === 'members') { page = previous; return; }
    if (page === 'news') news.hide();
    page = 'list';
    reset();
  }
  async function change(action: () => Promise<void>) {
    if (loading) return;
    loading = true;
    try { await action(); }
    catch (issue) { session.status = errorText(issue); }
    finally { loading = false; }
  }
  async function chooseSpace(id:string) {
    reset();
    if (id !== session.spaceId) await session.selectSpace(id);
    if (!session.space?.direct) room = id;
  }
  async function switchTab(index:number) {
    if (loading) return;
    reset();
    if (index === 0 || index === 2) {
      const id = session.rooms.find(r => r.id === room)?.id ?? session.rooms[0]?.id;
      if (direct && id) await change(() => chooseSpace(id));
    }
    tab = index;
  }
  function enterChat() {
    reset();
    news.hide();
    page = 'chat';
    session.reading = true;
  }
  function showPeople() { previous = page; page = 'members'; }
  function show(kind:Kind) { sheet = null; open(kind); }
  $effect(() => {
    session.reading = page === 'chat' && !modal && !session.threadRoot && !showingCall;
    const channel = session.channelId;
    if (!session.reading || !channel) return;
    const read = () => { if (!document.hidden) void session.markVisibleRead(channel); };
    read();
    document.addEventListener('visibilitychange', read);
    return () => document.removeEventListener('visibilitychange', read);
  });
  $effect(() => {
    if (session.space && !session.space.direct) room = session.space.id;

  });
  let lastSpace = '';
  $effect(() => {
    const id = session.spaceId;
    if (!id || !session.channelId) return;
    if (id !== lastSpace && session.space?.direct) {
      tab = 1;
      if (lastSpace) enterChat();
    }
    lastSpace = id;
  });
  onMount(() => {
    function key(e:KeyboardEvent) {
      if (e.key !== 'Escape' || modal || document.querySelector('dialog[open], .picker')) return;
      back();
    }
    window.addEventListener('keydown',key);
    return () => { window.removeEventListener('keydown',key); session.reading = true; };
  });
</script>

<div class="phone" class:terminal={!prefs.adequate} class:inside={page !== 'list'}>
  {#if !prefs.adequate}
    <div class="term-brand"><strong>БРЕД</strong><b>{session.space?.name ?? 'Чаты'}</b><span>{online} online</span></div>
  {/if}
  {#if page === 'list'}
    <header class="mast">
      <div class="mast-line">
        <h1>{tabs[tab].title}</h1>
        {#if tab === 3}
          <button class="tap" aria-label="Настройки" onclick={settings}><Icon name="gear" size={23}/></button>
        {:else}
          <button class="tap" aria-label="Поиск" aria-pressed={search} onclick={() => { query=''; search=!search; }}>
            <Icon name={search ? 'close' : 'search'} size={22}/>
          </button>
          <button class="tap add" aria-label={tab===1 ? 'Написать' : 'Создать'} onclick={() => tab === 1 ? show('личное') : sheet='new'}>
            <Icon name={tab === 1 ? 'pencil' : 'plus'} size={24}/>
          </button>
        {/if}
      </div>
      {#if (tab === 0 || tab === 2) && session.rooms.length}
        <div class="workspace">
          <button onclick={() => sheet='spaces'}><span class="space-dot">{session.rooms.find(r=>r.id===room)?.name[0]?.toUpperCase() ?? 'Б'}</span>
            <b>{session.rooms.find(r=>r.id===room)?.name ?? 'Пространства'}</b><Icon name="caret" size={16}/>
          </button>
          {#if room && !direct}
            <button onclick={showPeople} aria-label="Участники"><Icon name="people" size={18}/>{online} в сети</button>
          {/if}
        </div>
      {/if}
    </header>
  {:else}
    <header class="conversation">
      <button class="tap" onclick={back} aria-label="Назад"><Icon name="back" size={24}/></button>
      {#if page === 'chat' && !session.threadRoot}
        <button class="topic" onclick={showPeople}>
          {#if direct}<Avatar id={session.space?.direct ?? ''} nick={title}/>{:else}<span class="hash-icon"><Icon name="hash" size={21}/></span>{/if}
          <span><b>{title || 'Чат'}</b><small>{direct ? (session.members.find(m=>m.id===session.space?.direct)?.online ? 'В сети' : 'Личный чат') : session.space?.name + ' · ' + online + ' в сети'}</small></span>
        </button>
        <button class="tap" aria-label="Звонок" onclick={()=>{if(call.active) minimized=false; else chooseCall=true;}}><Icon name="phone" size={20}/></button>
        <button class="tap" aria-label="Поиск в чате"  onclick={()=>{ query=''; search=!search; }}><Icon name="search" size={21}/></button>
      {:else}
        <b>{page === 'members' ? 'Участники' : page === 'news' ? 'Обновления' : 'Ветка'}</b>
      {/if}
    </header>
  {/if}
  {#if search}
    <label class="find"><Icon name="search" size={17}/>
      <!-- svelte-ignore a11y_autofocus -->
      <input type="search" autofocus placeholder={page==='chat' ? 'Поиск в сообщениях' : 'Поиск'} bind:value={query}/>
      <button aria-label="Закрыть поиск" onclick={reset}><Icon name="close" size={16}/></button>
    </label>
  {/if}
  {#if call.active}
    {#if minimized}
      {#if call.screenOn}<button class="sharing-stop" onclick={()=>call.toggleScreen()}>Остановить показ экрана</button>{/if}
      {#if call.sharingMusic}<button class="sharing-stop" onclick={()=>call.stopMusic()}>Остановить трансляцию музыки</button>{/if}
      <button class="return-call"  onclick={()=>minimized=false}><Icon name="phone"/>Вернуться в звонок{call.camOn?' · камера включена':''}</button>
    {:else}
      <PhoneCall minimize={()=>minimized=true}/>
    {/if}
  {/if}
  {#if page==='members'}
    <Members oninvite={() => show('приглашение')} />
  {:else if page==='news'}
    <NewsPage/>
  {:else if page==='chat'}
    {#if session.threadRoot}
      <ThreadPane/>
    {:else}
      <Feed head={false} filter={query} avatars={prefs.adequate}/>
    {/if}
    {#key session.threadRoot || session.channelId}
      <Composer phone {drafts}/>
    {/key}
  {:else}
    <main class="directory" aria-busy={loading}>
      {#if tab===3}
        <div class="identity"><Avatar id={session.me} nick={session.nick} size="lg"/><strong>{session.nick}</strong>
          <span>{session.link.text}</span></div>
        <div class="grouped">
          <button onclick={()=>show('профиль')}><Icon name="pencil" size={20}/>Изменить профиль</button>
          <button onclick={settings}><Icon name="gear" size={20}/>Настройки</button>
          <button onclick={()=>{news.show();page='news';}}><Icon name="bell" size={20}/>Обновления {news.unread || ''}</button>
          <button onclick={arcade}><Icon name="game" size={20}/>Игры</button>
        </div>
        <LinkedDevices/>
      {:else if tab===1}
        {#each directs as d (d.id)}
          <button class="entry" onclick={()=>change(async()=>{ await chooseSpace(d.id); enterChat(); })}>
            <Avatar id={d.direct || d.id} nick={d.name}/>
            <span class="summary"><b>{d.name}</b><small>{session.members.find(m=>m.id===d.direct)?.online ? 'В сети' : 'Личная переписка'}</small></span>
            {#if d.unread}<span class="badge">{d.unread}</span>{/if}
          </button>
        {:else}
          <p class="empty-note">{query ? 'Никого не нашли' : 'Здесь будут личные сообщения'}</p>
          <button class="primary-action" onclick={()=>show('личное')}>Написать человеку</button>
        {/each}
      {:else if !session.rooms.length}
        <section class="first">
          <div class="welcome" aria-hidden="true"><span><Icon name="chat" size={40}/></span><span><Icon name="hash" size={32}/></span></div>
          <h2>Начните общение</h2>
          <p>Создайте пространство для друзей или присоединитесь по ссылке.</p>
          <button class="primary-action" onclick={()=>show('пространство')}><Icon name="plus" size={20}/>Создать пространство</button>
          <button class="by-link" onclick={()=>show('ссылка')}><Icon name="link" size={20}/>Войти по ссылке</button>
          <button onclick={()=>switchTab(3)}>Подключить устройство</button>
        </section>
      {:else}
        {#each channels as c, i (c.id)}
          {@const participants=session.voiceIds(c.id)}
          {#if !i || channels[i-1].category!==c.category}
            <h2 class="category">{c.category || (tab===2 ? 'Комнаты' : 'Каналы')}</h2>
          {/if}
          <button class="entry" class:unread={c.unread>0} onclick={()=>change(async()=>{
            if (c.voice) { minimized=false; if (call.channel!==c.id) await session.joinVoice(c.id); return; }
            await session.selectChannel(c.id);
            enterChat();
          })}>
            <span class="hash-icon" class:live={c.voice && participants.length>0}><Icon name={c.voice?'speaker':'hash'} size={22}/></span>
            <span class="summary">
              <b>{c.name}</b>
              {#if c.voice}<small>{call.channel===c.id ? 'Вы в комнате' : participants.length ? participants.map(id=>session.members.find(m=>m.id===id)?.nick ?? id.slice(0,6)).join(', ') : 'Присоединиться'}</small>
              {:else if c.preview || c.last_ts}<small>{c.preview || 'Вложение'}</small>{/if}
            </span>
            <span class="trailing">
              {#if c.last_ts}<time>{time(c.last_ts)}</time>{/if}
              {#if c.unread}<span class="badge">{c.unread}</span>{:else if c.voice}<Icon name="phone" size={19}/>{/if}
            </span>
          </button>
        {:else}
          <p class="empty-note">{query ? 'Ничего не найдено' : tab===2 ? 'Пока нет голосовых комнат' : 'Пока нет каналов'}</p>
          {#if !query}<button class="primary-action" onclick={()=>show('канал')}>Создать канал</button>{/if}
        {/each}
      {/if}
    </main>
    <nav class="phone-tabs" aria-label="Основная навигация">
      {#each tabs as item,i}
        <button aria-current={tab===i?'page':undefined} onclick={()=>switchTab(i)}>
          <span><Icon name={item.icon} size={22}/>{#if i===1 && unread}<i>{unread}</i>{/if}</span>
          {item.title}
        </button>
      {/each}
    </nav>
  {/if}

  {#if chooseCall}
    <button class="shade" aria-label="Отмена" onclick={()=>chooseCall=false}></button>
    <div class="phone-sheet" role="dialog" aria-label="Голосовые комнаты">
      {#if direct && session.channelId}
        <h2>{title}</h2>
        <button disabled={loading} onclick={()=>change(async()=>{
          const id=session.space?.direct;
          const channel=session.channelId;
          if (!id || !channel) return;
          chooseCall=false;
          await session.joinVoice(channel);
          if (call.active && call.channel===channel) session.status=await call.ring([id]);
        })}><Icon name="phone"/>Позвонить</button>
      {:else}
      <h2>Голосовые комнаты</h2>
      {#each session.channels.filter(c=>c.voice) as voice (voice.id)}
        <button disabled={loading} onclick={()=>change(async()=>{
          chooseCall=false;
          await session.joinVoice(voice.id);
        })}><Icon name="phone"/>{voice.name}</button>
      {:else}
        <p>Пока нет голосовых комнат.</p>
        <button onclick={()=>{chooseCall=false;show('канал');}}>Создать комнату</button>
      {/each}
      {/if}
    </div>
  {/if}
  {#if sheet}
    <button class="shade" aria-label="Закрыть меню" onclick={reset}></button>
    <div class="phone-sheet" role="dialog" aria-label={sheet==='spaces'?'Пространства':'Создать'}>
      <div class="handle"></div>
      <h2>{sheet==='spaces'?'Пространства':'Создать'}</h2>
      {#if sheet==='spaces'}
        {#each session.rooms as r (r.id)}
          <button class:chosen={r.id===room} onclick={()=>change(()=>chooseSpace(r.id))}><Avatar id={r.id} nick={r.name}/>{r.name}{#if r.unread}<span class="badge">{r.unread}</span>{/if}</button>
        {/each}
      {:else if room}
        <button onclick={()=>show('канал')}><Icon name="hash" size={21}/>Создать канал или комнату</button>
        <button onclick={()=>show('приглашение')}><Icon name="people" size={21}/>Пригласить людей</button>
      {/if}
      <button onclick={()=>show('пространство')}><Icon name="plus" size={21}/>Создать пространство</button>
      <button onclick={()=>show('ссылка')}><Icon name="link" size={21}/>Войти по ссылке</button>
    </div>
  {/if}
</div>
