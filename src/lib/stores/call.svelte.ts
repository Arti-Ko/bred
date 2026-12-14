// Состояние звонка. Отдельно от общей сессии: у звонка своя частота изменений
// (кадры идут десятками в секунду) и своё время жизни.

import { getCurrentWindow } from '@tauri-apps/api/window';
import type { UnlistenFn } from '@tauri-apps/api/event';

import {
  api,
  errorText,
  type Id,
  type MusicSource,
  type PlayerCommand,
  type PlayerState,
} from '../ipc';
import { Capture, missingCapabilities, Playback, sinkError, videoSupported, VoicePlayer } from '../media';
import { devices } from './devices.svelte';
import type { DeviceKind } from './prefs.svelte';
import { prefs } from './prefs.svelte';
import { platform } from '../platform';

/**
 * Шкала индикатора громкости.
 *
 * Логарифмическая: линейная среднеквадратичная громкость речи почти всё время
 * прижата к нулю, и полоска по ней стоит на месте. Нижняя граница — тишина
 * комнаты после шумодава, верхняя — обычный разговорный уровень, а не крик.
 */
const LEVEL_FLOOR_DB = -60;
const LEVEL_TOP_DB = -15;
/** Столько ступенек у индикатора: меньше — рвано, больше — лишние перерисовки. */
const LEVEL_STEPS = 12;
/** С какой ступеньки считаем, что человек говорит, а не дышит в микрофон. */
const SPEAKING_LEVEL = 2 / LEVEL_STEPS;

/**
 * Раздача своего плеера в комнату.
 *
 * Спрятана целиком: кнопка, которая включает трансляцию звука из вашего
 * плеера. Слушать чужой плеер приложение по-прежнему умеет — убрана только
 * возможность начать раздачу самому. Вернуть — поставить здесь `true`.
 */
export const SHARE_PLAYER: boolean = false;

export interface Participant {
  id: Id;
  /** Когда от участника последний раз приходил звук — для отметки «говорит». */
  spokeAt: number;
}

export class Call {
  active = $state(false);
  startedAt = $state(0);
  channel = $state<Id | null>(null);
  space = $state<Id | null>(null);
  micMuted = $state(false);
  /** Звук снимает и играет ядро, а не окно. */
  #native = false;
  camOn = $state(false);
  screenOn = $state(false);
  /** Идёт ли звук вместе с демонстрацией и доступен ли он вообще. */
  screenAudio = $state(false);
  screenAudioAvailable = $state(false);
  /** Звонок на всё окно, и режим «только демонстрация». */
  expanded = $state(false);
  screenOnly = $state(false);
  /**
   * Демонстрация во весь физический экран.
   *
   * Это не то же самое, что `expanded`: тот раскрывает звонок на всё окно, но
   * окно остаётся окном — сверху строка системы, снизу док, вокруг рамка. Здесь
   * в полноэкранный режим уходит само окно, и от чужого экрана человека не
   * отделяет уже ничего.
   */
  fullscreen = $state(false);
  /** Кто из собеседников показывает экран. */
  screens = $state<Id[]>([]);
  participants = $state<Participant[]>([]);
  /**
   * Свой поток. Именно реактивное состояние, а не геттер к приватному полю:
   * геттер не будил эффект, который присваивает поток элементу video, и
   * человек видел чёрный квадрат вместо себя.
   */
  stream = $state<MediaStream | null>(null);
  /** Своя демонстрация — для маленького превью у себя. */
  screenStream = $state<MediaStream | null>(null);
  #status = $state('');
  #statusTimer?: ReturnType<typeof setTimeout>;

  get status(): string { return this.#status; }
  set status(text: string) {
    clearTimeout(this.#statusTimer);
    this.#status = text;
    if (text) this.#statusTimer = setTimeout(() => { this.#status = ''; }, 5000);
  }
  /** Чего не хватает платформе. Непусто — звонки недоступны, и надо сказать честно. */
  gaps = $state<string[]>([]);
  /**
   * Насколько громко звучит собственный микрофон, 0..1, ступеньками.
   *
   * Своего голоса в звонке не слышно, и без индикатора «меня слышно?» узнаётся
   * только вопросом вслух — обычно после минуты речи в отключённый микрофон.
   */
  level = $state(0);
  /**
   * Что играет в комнате и у кого. Приезжает от ведущего, а не считается
   * локально: источник звука один на всех, и состояние у него тоже одно.
   */
  player = $state<PlayerState | null>(null);
  /** Что можно подключить. Заполняется, когда открывают выбор источника. */
  sources = $state<MusicSource[]>([]);
  /** Транслируем ли звук мы сами. */
  sharingMusic = $state(false);
  /** Открыт ли выбор источника. */
  musicPicker = $state(false);

  #capture: Capture | null = null;
  #playback: Playback | null = null;
  #voice: VoicePlayer | null = null;
  #poll: number | null = null;
  /**
   * Когда от кого последний раз приходил звук.
   *
   * Реактивное состояние, а не обычная Map: подсветка говорящего — самое
   * быстрое, что есть в звонке, а из Map она обновлялась только когда
   * перерисовку вызывало что-то другое, то есть раз в полторы секунды.
   */
  #speakers = $state<Record<Id, number>>({});
  /**
   * Несглаженная громкость. Обычное поле, а не состояние: она меняется полсотни
   * раз в секунду, а перерисовывать индикатор надо на порядок реже.
   */
  #rawLevel = 0;
  /** Что было развёрнуто до полного экрана — чтобы вернуть, а не сбросить. */
  #beforeFullscreen: { expanded: boolean; screenOnly: boolean } | null = null;
  /** Слежение за окном: из полного экрана можно выйти и мимо нашей кнопки. */
  #unwatchWindow: UnlistenFn | null = null;

  get localStream(): MediaStream | null {
    return this.stream;
  }

  /** Говорит ли участник прямо сейчас (звук приходил меньше 400 мс назад). */
  speaking(id: Id): boolean {
    const at = this.#speakers[id];
    return at !== undefined && Date.now() - at < 400;
  }

  /** Говорим ли сейчас мы сами. Выключенный микрофон — сразу нет, без задержки. */
  get speakingSelf(): boolean {
    return !this.micMuted && this.level > SPEAKING_LEVEL;
  }

  /**
   * Принять громкость микрофона от захвата.
   *
   * Вверх — сразу, вниз — плавно: индикатор, гаснущий в паузах между слогами,
   * мигает и читается хуже, чем неподвижный. Наружу отдаём ступеньками, иначе
   * полсотни перерисовок в секунду ради полоски в три пикселя.
   */
  /** Уровень микрофона от ядра — когда звук снимает оно, а не окно. */
  takeMicLevel(rms: number): void {
    if (this.#native && !this.micMuted) this.#takeLevel(rms);
  }

  /**
   * Звук через ядро: микрофон и колонки мимо окна. На слабом ноутбуке окно
   * первым лишается процессора, и раньше вместе с ним вставал звук.
   *
   * Не вышло — возвращаемся к звуку через окно: звонок со старым звуком лучше
   * звонка без звука. `localStorage['bred.webAudio'] = '1'` включает старый
   * путь принудительно — на крайний случай и для сравнения.
   */
  async #startNativeAudio(): Promise<boolean> {
    try {
      if (localStorage.getItem('bred.webAudio') === '1') return false;
    } catch {
      // нет хранилища — значит, и принудительного старого пути
    }
    try {
      await api.nativeAudioStart(prefs.devices.mic?.label ?? null, prefs.devices.speaker?.label ?? null);
      return true;
    } catch (error) {
      this.status = `звук через ядро не поднялся: ${errorText(error)} — играем через окно`;
      return false;
    }
  }

  #takeLevel(rms: number): void {
    const db = 20 * Math.log10(Math.max(rms, 1e-6));
    const value = Math.max(0, Math.min(1, (db - LEVEL_FLOOR_DB) / (LEVEL_TOP_DB - LEVEL_FLOOR_DB)));
    this.#rawLevel = value > this.#rawLevel ? value : this.#rawLevel + (value - this.#rawLevel) * 0.2;
    const shown = Math.round(this.#rawLevel * LEVEL_STEPS) / LEVEL_STEPS;
    if (shown !== this.level) this.level = shown;
  }

  // ── общий плеер ─────────────────────────────────────────────────────────

  /** Играет ли плеер в этой комнате, а не в соседней. */
  get playerHere(): boolean {
    return this.player !== null && this.player.channel === this.channel;
  }

  /** Громкость общего плеера у себя. Соседей она не касается. */
  get musicVolume(): number {
    return prefs.musicVolume;
  }

  setMusicVolume(value: number): void {
    prefs.setMusicVolume(value);
    void api.setMusicVolume(value).catch(() => undefined);
  }

  /** Открыть или закрыть выбор источника. Список спрашиваем при открытии:
   *  приложения запускают и закрывают, а список, собранный час назад, врёт. */
  async toggleMusicPicker(): Promise<void> {
    this.musicPicker = !this.musicPicker;
    if (this.musicPicker) await this.loadSources();
  }

  /** Спросить у системы, чей звук можно подключить. */
  async loadSources(): Promise<void> {
    try {
      this.sources = await api.musicSources();
    } catch (error) {
      this.sources = [];
      this.status = errorText(error);
    }
  }

  /** Включить звук приложения на всю комнату. Захватывает и кодирует ядро. */
  async startMusic(source: string): Promise<void> {
    if (!this.active) return;
    try {
      await api.musicStart(source);
      this.sharingMusic = true;
      this.musicPicker = false;
      this.status = '';
      await this.refreshPlayer();
    } catch (error) {
      this.sharingMusic = false;
      this.status = errorText(error);
    }
  }

  /** Выключить свою трансляцию. */
  async stopMusic(): Promise<void> {
    this.sharingMusic = false;
    await api.musicStop().catch(() => undefined);
    this.player = null;
  }

  /** Нажать кнопку на пульте — своём или чужом. */
  async musicCommand(command: PlayerCommand): Promise<void> {
    try {
      await api.musicControl(command);
    } catch (error) {
      this.status = errorText(error);
    }
  }

  /** Перечитать состояние плеера. Зовётся по уведомлению от ядра. */
  async refreshPlayer(): Promise<void> {
    if (!this.space) {
      this.player = null;
      return;
    }
    try {
      this.player = await api.playerState(this.space);
    } catch {
      // Ядро ответит на следующем уведомлении — паниковать не из-за чего.
    }
  }

  /** Громкость собеседника: 0 — не слышно, 1 — как есть, до 4 — усиление. */
  volume(author: Id): number {
    return prefs.volumes[author] ?? 1;
  }

  setVolume(author: Id, value: number): void {
    prefs.setVolume(author, value);
    void api.setVoiceVolume(author, value).catch(() => undefined);
  }

  /**
   * Позвать в свою комнату: у них зазвонит звонок с кнопкой «подключиться».
   * Пустой список — всех в пространстве, кто не здесь.
   */
  async ring(to: Id[] = []): Promise<string> {
    if (!this.active) return 'сначала зайдите в комнату';
    try {
      const reached = await api.ring(to);
      if (reached === 0) {
        return to.length === 0
          ? 'позвать некого: в сети никого, кто не в комнате'
          : 'зов не дошёл: человек не в сети или уже в комнате';
      }
      return to.length === 0 ? `позвали: зов дошёл до ${reached}` : 'позвали — зов дошёл';
    } catch (error) {
      return errorText(error);
    }
  }

  /**
   * Ядро сообщило, кто говорит прямо сейчас. Список — вся правда: кого в нём
   * нет, тот замолчал, и рамка гаснет сразу, а не со следующим опросом.
   */
  noteSpeaking(authors: Id[]): void {
    const now = Date.now();
    this.#speakers = Object.fromEntries(authors.map((author) => [author, now]));
  }

  /** Есть ли у платформы картинка. Без неё звонок остаётся голосовым. */
  get videoAvailable(): boolean {
    return videoSupported();
  }

  attachCanvas(author: Id, canvas: HTMLCanvasElement | null, track: 'video' | 'screen' = 'video'): void {
    this.#playback?.attachCanvas(author, canvas, track);
  }

  /** Развернуть звонок на всё окно и обратно. */
  toggleExpanded(): void {
    // Из полного экрана «свернуть» обязано выводить именно из него, иначе
    // кнопка выглядит сломанной: нажал — ничего не изменилось.
    if (this.fullscreen) {
      void this.exitFullscreen();
      return;
    }
    this.expanded = !this.expanded;
    if (!this.expanded) this.screenOnly = false;
  }

  /** Полный экран для чужой демонстрации — туда и обратно. */
  async toggleFullscreen(): Promise<void> {
    if (this.fullscreen) await this.exitFullscreen();
    else await this.enterFullscreen();
  }

  async enterFullscreen(): Promise<void> {
    if (this.fullscreen || this.screens.length === 0) return;
    // На телефоне окно и так во весь экран: остаётся только убрать всё, кроме
    // демонстрации.
    if (!platform.fullscreen) {
      this.expanded = true;
      this.screenOnly = true;
      return;
    }
    if (!(await this.#setWindowFullscreen(true))) return;

    this.#beforeFullscreen = { expanded: this.expanded, screenOnly: this.screenOnly };
    this.fullscreen = true;
    // Полный экран без «только экрана» показывал бы чужую демонстрацию рядом с
    // плитками камер — то есть мелко, ровно там, где хотели крупно.
    this.expanded = true;
    this.screenOnly = true;
    await this.#watchWindow();
  }

  async exitFullscreen(): Promise<void> {
    if (!this.fullscreen) return;
    await this.#setWindowFullscreen(false);
    this.#forgetFullscreen();
  }

  /**
   * Вернуть интерфейс из полного экрана, не трогая само окно.
   *
   * Отдельно от `exitFullscreen`, потому что окно могло выйти само: на macOS
   * это зелёная кнопка и Ctrl+Cmd+F, и тогда просить систему выйти повторно
   * незачем — надо лишь догнать состояние.
   */
  #forgetFullscreen(): void {
    this.fullscreen = false;
    const before = this.#beforeFullscreen;
    this.#beforeFullscreen = null;
    this.expanded = before?.expanded ?? false;
    this.screenOnly = before?.screenOnly ?? false;
    this.#unwatchWindow?.();
    this.#unwatchWindow = null;
  }

  async #setWindowFullscreen(on: boolean): Promise<boolean> {
    try {
      await getCurrentWindow().setFullscreen(on);
      return true;
    } catch (error) {
      // Платформа не дала полноэкранный режим. Сказать честно лучше, чем
      // оставить человека с кнопкой, которая молча ничего не делает.
      this.status = errorText(error);
      return false;
    }
  }

  /**
   * Следить, не вышло ли окно из полного экрана помимо нас.
   *
   * Полный экран снимается и средствами системы, и тогда интерфейс остался бы
   * в режиме «только экран» с кнопкой «из полного экрана» — при обычном окне.
   */
  async #watchWindow(): Promise<void> {
    try {
      const window = getCurrentWindow();
      this.#unwatchWindow = await window.onResized(async () => {
        if (!this.fullscreen) return;
        if (!(await window.isFullscreen())) this.#forgetFullscreen();
      });
    } catch {
      // Без слежения полный экран работает, просто выходить из него придётся
      // нашей же кнопкой. Это не повод не пускать в него вовсе.
    }
  }

  /** Оставить на экране только демонстрацию, без плиток с камерами. */
  toggleScreenOnly(): void {
    this.screenOnly = !this.screenOnly;
    if (this.screenOnly) this.expanded = true;
  }

  /** Звук вместе с демонстрацией: включается и выключается на лету. */
  toggleScreenAudio(): void {
    if (!this.screenAudioAvailable) return;
    this.screenAudio = !this.screenAudio;
    this.#capture?.setScreenAudio(this.screenAudio);
  }

  /** Показать или убрать демонстрацию своего экрана. */
  async toggleScreen(): Promise<void> {
    if (!this.active || !this.#capture) return;
    try {
      if (this.screenOn) {
        this.#capture.stopScreen();
        this.#forgetScreen();
      } else {
        await this.#capture.startScreen(
          (message) => (this.status = message),
          () => this.#forgetScreen(),
        );
        this.screenOn = this.#capture.sharingScreen;
        this.screenStream = this.#capture.screenStream;
        // Системный звук отдаёт не каждая платформа: на macOS вебвью его не
        // даёт вовсе, поэтому проверяем дорожку, а не полагаемся на запрос.
        this.screenAudioAvailable = this.#capture.screenHasAudio;
        this.screenAudio = this.screenAudioAvailable;
        if (!this.screenAudioAvailable) {
          this.status = 'система не отдала звук экрана — идёт только картинка';
        }
      }
    } catch (error) {
      // Отказ в системном диалоге выбора окна — не ошибка, просто передумали.
      this.screenOn = false;
      const text = errorText(error);
      if (!/denied|abort|NotAllowed/i.test(text)) this.status = text;
    }
  }

  /** Показ кончился — нашей кнопкой или системной. */
  #forgetScreen(): void {
    this.screenOn = false;
    this.screenStream = null;
    this.screenAudio = false;
    this.screenAudioAvailable = false;
  }

  async join(space: Id, channel: Id, withVideo: boolean): Promise<void> {
    const gaps = missingCapabilities();
    if (gaps.length > 0) {
      this.gaps = gaps;
      this.status = `звонки недоступны: платформа без ${gaps.join(', ')}`;
      return;
    }

    try {
      // Звук собеседников играет один плеер: сводит их ядро. Подписываемся до
      // входа в комнату — иначе первые слова пришедших упали бы в никуда.
      const [micId, cameraId, speakerId] = await Promise.all([
        devices.resolve('mic'),
        devices.resolve('camera'),
        devices.resolve('speaker'),
      ]);
      this.#native = await this.#startNativeAudio();
      if (!this.#native) {
        this.#voice = new VoicePlayer();
        await this.#voice.start((message) => (this.status = message), speakerId);
      }
      // Возвращаем ранее настроенную громкость, чтобы не крутить её заново.
      for (const [author, value] of Object.entries(prefs.volumes)) {
        void api.setVoiceVolume(author, value).catch(() => undefined);
      }
      void api.setMusicVolume(prefs.musicVolume).catch(() => undefined);

      this.#playback = new Playback();
      await this.#playback.listen((message) => (this.status = message));

      this.#capture = new Capture();
      await this.#capture.start({
        audio: !this.#native,
        video: withVideo && videoSupported(),
        onError: (message) => (this.status = message),
        onLevel: (rms) => this.#takeLevel(rms),
        micId,
        cameraId,
      });

      await api.joinCall(space, channel);

      this.stream = this.#capture.stream;
      this.startedAt = Date.now();
      this.active = true;
      this.space = space;
      this.channel = channel;
      this.camOn = withVideo;
      this.micMuted = false;
      this.status = '';
      this.#startPolling();
      // В комнате уже может кто-то транслировать — панель обязана появиться
      // сразу, а не через два удара сердца ведущего.
      await this.refreshPlayer();
    } catch (error) {
      // Не оставляем захват висеть, если на полпути что-то отвалилось:
      // иначе индикатор камеры продолжит гореть при отсутствующем звонке.
      this.status = errorText(error);
      await this.leave();
    }
  }

  async leave(): Promise<void> {
    // Первым делом отпускаем экран: выйти из звонка и остаться в полноэкранном
    // окне без единой кнопки — это тупик, из которого не видно выхода.
    await this.exitFullscreen().catch(() => undefined);
    // Трансляцию гасим до всего остального: захват чужого приложения, который
    // пережил выход из звонка, — это уже не функция, а слежка.
    if (this.sharingMusic) await this.stopMusic().catch(() => undefined);
    // Ни одна поломка при остановке не должна запереть человека в звонке.
    try {
      this.#capture?.stop();
    } catch {
      // всё равно выходим
    }
    try {
      this.#playback?.stop();
    } catch {
      // всё равно выходим
    }
    try {
      this.#voice?.stop();
    } catch {
      // всё равно выходим
    }
    this.#capture = null;
    this.#playback = null;
    this.#voice = null;
    this.#native = false;
    if (this.#poll !== null) {
      window.clearInterval(this.#poll);
      this.#poll = null;
    }
    this.#speakers = {};
    this.#rawLevel = 0;
    this.level = 0;
    this.player = null;
    this.sources = [];
    this.musicPicker = false;
    this.participants = [];
    this.stream = null;
    this.screens = [];
    this.screenOn = false;
    this.screenStream = null;
    this.screenAudio = false;
    this.screenAudioAvailable = false;
    this.expanded = false;
    this.screenOnly = false;
    this.active = false;
    this.channel = null;
    this.space = null;
    this.camOn = false;

    await api.leaveCall().catch(() => undefined);
  }

  toggleMic(): void {
    this.micMuted = !this.micMuted;
    if (this.#native) void api.nativeAudioMute(this.micMuted).catch(() => undefined);
    else this.#capture?.setMuted(this.micMuted);
    // Выключенный микрофон отдаёт тишину, и полоска сползёт сама — но не сразу,
    // а за десяток блоков. Заметно: кнопку нажали, индикатор ещё живой.
    if (this.micMuted) {
      this.#rawLevel = 0;
      this.level = 0;
    }
  }

  /**
   * Выдать ключевой кадр по просьбе ядра — в звонке появился новый собеседник.
   *
   * Без этого он смотрел на чёрный прямоугольник до ближайшего кадра по
   * расписанию, то есть несколько секунд.
   */
  requestKeyframe(): void {
    this.#capture?.forceKeyframe();
  }

  /** Битрейт, подобранный ядром под реальный исходящий канал. */
  applyBitrate(track: string, bps: number): void {
    if (track !== 'video' && track !== 'screen') return;
    this.#capture?.setBitrate(track, bps);
  }

  /**
   * Камера — отдельной дорожкой захвата.
   *
   * Раньше её включали пересбором всего захвата: на секунду пропадал голос, а
   * идущая демонстрация экрана молча обрывалась.
   */
  /** Выбор в настройках: запомнить и, если идёт звонок, переключиться сразу. */
  async chooseDevice(kind: DeviceKind, id: string): Promise<void> {
    const option = devices.list(kind).find((device) => device.id === id);
    prefs.setDevice(kind, option ? { id: option.id, label: option.label } : null);
    await this.applyDevice(kind);
  }

  async applyDevice(kind: DeviceKind): Promise<void> {
    if (!this.active) return;
    const id = await devices.resolve(kind);
    const report = (message: string) => (this.status = message);
    try {
      if (this.#native && kind !== 'camera') {
        // Ядро переоткрывает оба устройства разом: доли секунды тишины.
        await api.nativeAudioStart(prefs.devices.mic?.label ?? null, prefs.devices.speaker?.label ?? null);
        if (this.micMuted) await api.nativeAudioMute(true);
        return;
      }
      if (kind === 'speaker') {
        await this.#voice?.setSink(id).catch((error) => report(sinkError(error)));
      } else if (kind === 'mic') {
        await this.#capture?.switchMic(id, report);
      } else {
        await this.#capture?.switchCamera(id, report);
        this.stream = this.#capture?.stream ?? null;
      }
    } catch (error) {
      this.status = errorText(error);
    }
  }

  async toggleCamera(): Promise<void> {
    if (!this.active || !this.#capture) return;
    const next = !this.camOn;
    if (next && !videoSupported()) {
      this.status = 'эта платформа не умеет кодировать картинку — звонок остаётся голосовым';
      return;
    }
    const capture = this.#capture;
    try {
      await capture.setCamera(next, (message) => {
        if (capture === this.#capture) this.status = message;
      });
      if (capture !== this.#capture) return;
      this.stream = capture.stream;
      this.camOn = next && !!this.stream;
    } catch (error) {
      if (capture !== this.#capture) return;
      this.status = error instanceof Error && error.name === 'NotAllowedError'
        ? 'Нет доступа к камере. Повторите запрос в настройках устройств.'
        : errorText(error);
    }
  }

  /** Состав комнаты приходит из присутствия, а оно обновляется не мгновенно. */
  #startPolling(): void {
    const tick = async () => {
      try {
        const state = await api.callState();
        if (!state.channel) return;

        // Ушедшим освобождаем декодеры, иначе за долгий звонок с текучкой
        // их накопится по паре на каждого, кто когда-либо заходил.
        const present = new Set(state.participants);
        for (const previous of this.participants) {
          if (!present.has(previous.id)) {
            this.#playback?.forget(previous.id);
            delete this.#speakers[previous.id];
          }
        }

        this.participants = state.participants.map((id) => ({
          id,
          spokeAt: this.#speakers[id] ?? 0,
        }));
        this.screens = this.#playback?.sharingScreen() ?? [];
        // Демонстрацию сняли — держать полный экран больше не на чем, там
        // остался бы чёрный прямоугольник во весь монитор.
        if (this.fullscreen && this.screens.length === 0) void this.exitFullscreen();
      } catch {
        // Молча: звонок важнее, чем точность списка на одном тике.
      }
    };
    void tick();
    this.#poll = window.setInterval(tick, 1500);
  }
}

export const call = new Call();
