/** 一级告警提示音：Web Audio 合成（不引入音频文件），可注入 AudioContext 便于单测。
 *  浏览器自动播放策略要求先有用户手势：`unlock()` 在首次点击/按键后调用，之后 `play()` 才稳定发声。 */

export type AudioParamLike = { value: number };

export type OscillatorLike = {
  type: string;
  frequency: AudioParamLike;
  connect: (target: unknown) => void;
  start: () => void;
  stop: (when: number) => void;
};

export type GainLike = { gain: AudioParamLike; connect: (target: unknown) => void };

export type AudioContextLike = {
  currentTime: number;
  destination: unknown;
  state?: string;
  resume?: () => Promise<void> | void;
  createOscillator: () => OscillatorLike;
  createGain: () => GainLike;
};

export type AudioContextCtor = new () => AudioContextLike;

export type CriticalChime = {
  /** 播放一次提示音；返回是否真的发出（没有 AudioContext 或抛错时为 false）。 */
  play: () => boolean;
  /** 用户手势里调用，让后续 play 不被自动播放策略拦截。 */
  unlock: () => void;
};

export type ChimeOptions = {
  audioCtor?: AudioContextCtor | null;
  frequencyHz?: number;
  gainValue?: number;
  durationSeconds?: number;
};

export function createCriticalChime(options: ChimeOptions = {}): CriticalChime {
  const ctor = options.audioCtor === undefined ? resolveAudioCtor() : options.audioCtor;
  const frequency = options.frequencyHz ?? 880;
  const gainValue = options.gainValue ?? 0.05;
  const duration = options.durationSeconds ?? 0.25;
  let context: AudioContextLike | null = null;

  const ensureContext = (): AudioContextLike | null => {
    if (!ctor) return null;
    if (!context) {
      try {
        context = new ctor();
      } catch {
        context = null;
      }
    }
    return context;
  };

  return {
    unlock() {
      const created = ensureContext();
      if (!created) return;
      try {
        void created.resume?.();
      } catch {
        // 解锁失败就等下一次手势，不影响界面。
      }
    },
    play() {
      const created = ensureContext();
      if (!created) return false;
      try {
        const oscillator = created.createOscillator();
        const gain = created.createGain();
        oscillator.type = "square";
        oscillator.frequency.value = frequency;
        gain.gain.value = gainValue;
        oscillator.connect(gain);
        gain.connect(created.destination);
        oscillator.start();
        oscillator.stop(created.currentTime + duration);
        return true;
      } catch {
        return false;
      }
    },
  };
}

/** 浏览器里取 AudioContext 构造器；SSR/不支持时返回 null。 */
function resolveAudioCtor(): AudioContextCtor | null {
  if (typeof window === "undefined") return null;
  const candidate =
    (window as unknown as { AudioContext?: AudioContextCtor }).AudioContext ??
    (window as unknown as { webkitAudioContext?: AudioContextCtor }).webkitAudioContext;
  return candidate ?? null;
}
