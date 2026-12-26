// SPDX-License-Identifier: GPL-3.0-or-later
// Keeping a phone's screen on while it plays (the Screen Wake Lock API),
// so that it doesn't lock by itself: a locked phone stops the page, its
// audio and its decoders. The logic without the page (unit-tested);
// state.ts gives it the browser.

/** Never, until 30 minutes after the last touch, or as long as it plays. */
export type AwakeMode = "off" | "30" | "play";
export const AWAKE_MODES: AwakeMode[] = ["off", "30", "play"];
export const AWAKE_MS = 30 * 60_000;

/** What `navigator.wakeLock.request()` gives. */
export interface Lock {
  release(): Promise<void>;
  addEventListener(type: "release", f: () => void): void;
}

export class Awake {
  private mode: AwakeMode = "off";
  private playing = false;
  private visible = true;
  private touched: number;
  private lock: Lock | null = null;
  private asking = false;
  private timer: unknown;
  private request: () => Promise<Lock>;
  private now: () => number;
  private later: (f: () => void, ms: number) => unknown;
  private cancel: (t: unknown) => void;

  /** `request` rejects when the browser refuses (a low battery). */
  constructor(
    request: () => Promise<Lock>,
    now: () => number = () => performance.now(),
    later: (f: () => void, ms: number) => unknown = (f, ms) => setTimeout(f, ms),
    cancel: (t: unknown) => void = (t) => clearTimeout(t as number),
  ) {
    this.request = request;
    this.now = now;
    this.later = later;
    this.cancel = cancel;
    this.touched = now();
  }

  /** The setting, whether audio is heard, whether the page is in view. */
  set(mode: AwakeMode, playing: boolean, visible: boolean): void {
    // starting to play is a touch too
    if (playing && !this.playing) this.touched = this.now();
    this.mode = mode;
    this.playing = playing;
    this.visible = visible;
    this.update();
  }

  touch(): void {
    this.touched = this.now();
    this.update();
  }

  get held(): boolean {
    return this.lock !== null;
  }

  private wanted(): boolean {
    if (this.mode === "off" || !this.playing || !this.visible) return false;
    return this.mode === "play" || this.now() - this.touched < AWAKE_MS;
  }

  private update(): void {
    this.cancel(this.timer);
    if (!this.wanted()) {
      const l = this.lock;
      this.lock = null;
      void l?.release().catch(() => {});
      return;
    }
    if (this.mode === "30") this.timer = this.later(() => this.update(), this.touched + AWAKE_MS - this.now() + 10);
    if (!this.lock && !this.asking) void this.ask();
  }

  /** Refused, or taken away by the system: asked for again at the next
   * touch or when the page comes back, not at once. */
  private async ask(): Promise<void> {
    this.asking = true;
    try {
      const l = await this.request();
      if (!this.wanted()) {
        await l.release();
        return;
      }
      this.lock = l;
      l.addEventListener("release", () => {
        if (this.lock === l) this.lock = null;
      });
    } catch {
      // the phone's own timer rules
    } finally {
      this.asking = false;
    }
  }
}
