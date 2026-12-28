import { createContext } from 'svelte';
import { goto } from '$app/navigation';
import { fetchApi } from '#lib/postbox';
import type { Player as PlayerJsInstance } from 'player.js';

export interface ActiveTrack {
	videoId: string;
	title: string;
	uploader: string;
	embedUrl: string;
	playlistId?: string | null;
	isAdult?: boolean;
}

export interface NextTrack {
	videoId: string;
	title: string;
	playlistId: string;
}

const RESUME_KEY = 'aurahub_player_resume';
const AUTOPLAY_KEY = 'aurahub_autoplay_next';
const MAX_RESUME_ENTRIES = 200;
const LOCAL_SAVE_INTERVAL_MS = 3000;
const REMOTE_SAVE_INTERVAL_MS = 10000;
const AUTO_NEXT_SECONDS = 5;

interface WatchProgressResponse {
	positionSeconds?: number;
	durationSeconds?: number;
	completed?: boolean;
}

interface MiniPlayerAuthHooks {
	isAuthenticated: () => boolean;
	isAuthLoaded?: () => boolean;
}

type ResumeMap = Record<string, { time: number; updatedAt: number }>;

function readResumeMap(): ResumeMap {
	if (typeof localStorage === 'undefined') return {};
	try {
		const raw = localStorage.getItem(RESUME_KEY);
		if (!raw) return {};
		const parsed: unknown = JSON.parse(raw);
		return parsed && typeof parsed === 'object' ? (parsed as ResumeMap) : {};
	} catch {
		return {};
	}
}

function getSavedTime(videoId: string): number {
	const entry = readResumeMap()[videoId];
	return entry && typeof entry.time === 'number' && entry.time > 3 ? entry.time : 0;
}

function saveResumeTime(videoId: string, time: number, duration: number) {
	if (typeof localStorage === 'undefined' || !videoId) return;
	try {
		const map = readResumeMap();
		if (time <= 3 || (duration > 0 && time / duration >= 0.95)) {
			if (!(videoId in map)) return;
			delete map[videoId];
		} else {
			map[videoId] = { time, updatedAt: Date.now() };
			const keys = Object.keys(map);
			if (keys.length > MAX_RESUME_ENTRIES) {
				keys
					.sort((a, b) => (map[a]?.updatedAt ?? 0) - (map[b]?.updatedAt ?? 0))
					.slice(0, keys.length - MAX_RESUME_ENTRIES)
					.forEach((k) => delete map[k]);
			}
		}
		localStorage.setItem(RESUME_KEY, JSON.stringify(map));
	} catch {
		/* ignore storage quota/privacy errors */
	}
}

function readAutoplayPref(): boolean {
	if (typeof localStorage === 'undefined') return true;
	try {
		return localStorage.getItem(AUTOPLAY_KEY) !== 'false';
	} catch {
		return true;
	}
}

export function formatPlayerTime(seconds: number): string {
	if (!Number.isFinite(seconds) || seconds < 0) return '0:00';
	const total = Math.floor(seconds);
	const h = Math.floor(total / 3600);
	const m = Math.floor((total % 3600) / 60);
	const s = total % 60;
	if (h > 0) return `${h}:${m.toString().padStart(2, '0')}:${s.toString().padStart(2, '0')}`;
	return `${m}:${s.toString().padStart(2, '0')}`;
}

export class MiniPlayerState {
	track = $state<ActiveTrack | null>(null);
	nextTrack = $state<NextTrack | null>(null);
	docked = $state(false);
	slotEl = $state<HTMLElement | null>(null);

	// Player.js reactive state
	ready = $state(false);
	playing = $state(false);
	muted = $state(false);
	loop = $state(false);
	volume = $state(100);
	currentTime = $state(0);
	duration = $state(0);
	bufferedPercent = $state(0);
	resumedFrom = $state<number | null>(null);
	playerError = $state<string | null>(null);

	// Detected capabilities from Player.js ready handshake
	canPlayPause = $state(false);
	canSeek = $state(false);
	canMute = $state(false);
	canVolume = $state(false);
	canLoop = $state(false);
	supportsEnded = $state(false);
	supportsProgress = $state(false);

	// Playlist auto-next state
	autoplayNext = $state(readAutoplayPref());
	countdown = $state<number | null>(null);

	private instance: PlayerJsInstance | null = null;
	private attachedSrc = '';
	private attachGen = 0;
	private lastSavedAt = 0;
	private lastPersistedVideoId = '';
	private lastPersistedSecond = -1;
	private resumedForVideoId = '';
	private pendingAuthResume = false;
	private countdownTimer: ReturnType<typeof setInterval> | null = null;
	private authHooks: MiniPlayerAuthHooks;

	constructor(authHooks: MiniPlayerAuthHooks = { isAuthenticated: () => false }) {
		this.authHooks = authHooks;
	}

	private isAuthed(): boolean {
		return this.authHooks.isAuthenticated();
	}

	private isAuthResolved(): boolean {
		return this.authHooks.isAuthLoaded ? this.authHooks.isAuthLoaded() : true;
	}

	private persistProgress(
		videoId: string,
		time: number,
		duration: number,
		opts: { ended?: boolean; keepalive?: boolean } = {}
	) {
		if (!videoId) return;
		const ended = !!opts.ended;
		const safeTime = ended ? 0 : Math.max(0, time);
		const safeDur = Number.isFinite(duration) && duration > 0 ? duration : 0;
		const rounded = Math.floor(safeTime);

		if (!ended && safeTime <= 3 && this.lastPersistedVideoId !== videoId) return;
		if (!ended && this.lastPersistedVideoId === videoId && this.lastPersistedSecond === rounded) {
			return;
		}

		this.lastPersistedVideoId = videoId;
		this.lastPersistedSecond = ended ? -1 : rounded;

		if (this.isAuthed()) {
			void fetchApi(`/user/progress/${encodeURIComponent(videoId)}`, {
				method: 'PUT',
				body: JSON.stringify({
					positionSeconds: safeTime,
					durationSeconds: safeDur,
					completed: ended
				}),
				keepalive: !!opts.keepalive
			}).catch(() => {
				/* ignore transient network errors during progress sync */
			});
		} else {
			saveResumeTime(videoId, safeTime, safeDur);
		}
	}

	private applyResumeSeek(target: number, p: PlayerJsInstance) {
		if (target <= 3 || !this.canSeek || this.currentTime >= 5) return;
		const floored = Math.floor(target);
		p.setCurrentTime(floored);
		this.currentTime = floored;
		this.resumedFrom = floored;
	}

	private resolveInitialResume(gen: number, videoId: string, p: PlayerJsInstance) {
		if (this.resumedForVideoId === videoId) return;
		if (!this.isAuthResolved()) {
			this.pendingAuthResume = true;
			return;
		}
		this.pendingAuthResume = false;
		this.resumedForVideoId = videoId;

		if (this.isAuthed()) {
			void fetchApi<WatchProgressResponse>(`/user/progress/${encodeURIComponent(videoId)}`)
				.then((res) => {
					if (gen !== this.attachGen || !this.track || this.track.videoId !== videoId) return;
					if (res && !res.completed && typeof res.positionSeconds === 'number') {
						this.lastPersistedVideoId = videoId;
						this.lastPersistedSecond = Math.floor(res.positionSeconds);
						this.applyResumeSeek(res.positionSeconds, p);
					}
				})
				.catch(() => {
					/* ignore fetch errors when checking remote resume */
				});
		} else {
			const saved = getSavedTime(videoId);
			this.applyResumeSeek(saved, p);
		}
	}

	onAuthResolved() {
		if (!this.pendingAuthResume || !this.ready || !this.instance || !this.track) return;
		this.resolveInitialResume(this.attachGen, this.track.videoId, this.instance);
	}

	flushProgress(keepalive = false) {
		if (!this.track || !this.ready) return;
		this.persistProgress(this.track.videoId, this.currentTime, this.duration, { keepalive });
	}

	private resetPlaybackState() {
		this.ready = false;
		this.playing = false;
		this.currentTime = 0;
		this.duration = 0;
		this.bufferedPercent = 0;
		this.resumedFrom = null;
		this.playerError = null;
		this.canPlayPause = false;
		this.canSeek = false;
		this.canMute = false;
		this.canVolume = false;
		this.canLoop = false;
		this.supportsEnded = false;
		this.supportsProgress = false;
		this.pendingAuthResume = false;
		this.cancelCountdown();
	}

	async attachIframe(el: HTMLIFrameElement | null, src: string) {
		if (!el || !src) return;
		if (this.attachedSrc === src && this.instance?.elem === el) return;

		this.attachedSrc = src;
		const gen = ++this.attachGen;
		this.resetPlaybackState();

		const mod = await import('player.js');
		if (gen !== this.attachGen || !this.track || this.track.embedUrl !== src) return;

		const playerjs = mod.default;
		const p = new playerjs.Player(el);
		this.instance = p;

		p.on('ready', () => {
			if (gen !== this.attachGen) return;
			this.ready = true;
			this.canPlayPause = p.supports('method', 'play') || p.supports('method', 'pause');
			this.canSeek = p.supports('method', 'setCurrentTime');
			this.canMute = p.supports('method', 'mute') && p.supports('method', 'unmute');
			this.canVolume = p.supports('method', 'setVolume');
			this.canLoop = p.supports('method', 'setLoop');
			this.supportsEnded = p.supports('event', 'ended');
			this.supportsProgress = p.supports('event', 'progress');

			if (p.supports('method', 'getPaused')) {
				p.getPaused((paused) => {
					if (gen === this.attachGen) this.playing = !paused;
				});
			}
			if (p.supports('method', 'getMuted')) {
				p.getMuted((muted) => {
					if (gen === this.attachGen) this.muted = !!muted;
				});
			}
			if (p.supports('method', 'getVolume')) {
				p.getVolume((vol) => {
					if (gen === this.attachGen && typeof vol === 'number' && Number.isFinite(vol)) {
						this.volume = Math.max(0, Math.min(100, Math.round(vol)));
					}
				});
			}
			if (p.supports('method', 'getDuration')) {
				p.getDuration((dur) => {
					if (gen === this.attachGen && typeof dur === 'number' && Number.isFinite(dur)) {
						this.duration = dur;
					}
				});
			}
			if (p.supports('method', 'getLoop')) {
				p.getLoop((loop) => {
					if (gen === this.attachGen) this.loop = !!loop;
				});
			}

			if (p.supports('event', 'play')) {
				p.on('play', () => {
					if (gen !== this.attachGen) return;
					this.playing = true;
					this.playerError = null;
					this.cancelCountdown();
				});
			}
			if (p.supports('event', 'pause')) {
				p.on('pause', () => {
					if (gen !== this.attachGen) return;
					this.playing = false;
					if (this.track) {
						this.persistProgress(this.track.videoId, this.currentTime, this.duration);
					}
				});
			}
			if (p.supports('event', 'ended')) {
				p.on('ended', () => {
					if (gen !== this.attachGen) return;
					this.playing = false;
					if (this.track) {
						this.persistProgress(this.track.videoId, 0, this.duration, { ended: true });
					}
					if (!this.loop && this.autoplayNext && this.nextTrack) {
						this.startCountdown();
					}
				});
			}
			if (p.supports('event', 'timeupdate')) {
				p.on('timeupdate', (val) => {
					if (gen !== this.attachGen || !val) return;
					if (typeof val.seconds === 'number' && Number.isFinite(val.seconds)) {
						this.currentTime = val.seconds;
					}
					if (typeof val.duration === 'number' && Number.isFinite(val.duration)) {
						this.duration = val.duration;
					}
					const now = Date.now();
					const interval = this.isAuthed() ? REMOTE_SAVE_INTERVAL_MS : LOCAL_SAVE_INTERVAL_MS;
					if (this.track && now - this.lastSavedAt >= interval) {
						this.lastSavedAt = now;
						this.persistProgress(this.track.videoId, this.currentTime, this.duration);
					}
				});
			}
			if (p.supports('event', 'progress')) {
				p.on('progress', (val) => {
					if (gen !== this.attachGen || !val) return;
					if (typeof val.percent === 'number' && Number.isFinite(val.percent)) {
						this.bufferedPercent = Math.max(
							0,
							Math.min(100, val.percent <= 1 ? val.percent * 100 : val.percent)
						);
					}
				});
			}
			if (p.supports('event', 'error')) {
				p.on('error', () => {
					if (gen !== this.attachGen) return;
					this.playerError = 'Playback error reported by player.';
				});
			}

			if (this.track) {
				this.resolveInitialResume(gen, this.track.videoId, p);
			}
		});
	}

	private startCountdown() {
		this.cancelCountdown();
		this.countdown = AUTO_NEXT_SECONDS;
		this.countdownTimer = setInterval(() => {
			if (this.countdown === null) return;
			if (this.countdown <= 1) {
				this.playNextNow();
			} else {
				this.countdown -= 1;
			}
		}, 1000);
	}

	cancelCountdown() {
		if (this.countdownTimer) {
			clearInterval(this.countdownTimer);
			this.countdownTimer = null;
		}
		this.countdown = null;
	}

	setNextTrack(next: NextTrack | null) {
		this.nextTrack = next;
	}

	toggleAutoplayNext() {
		this.autoplayNext = !this.autoplayNext;
		if (!this.autoplayNext) this.cancelCountdown();
		try {
			localStorage.setItem(AUTOPLAY_KEY, String(this.autoplayNext));
		} catch {
			/* ignore storage errors */
		}
	}

	playNextNow() {
		const next = this.nextTrack;
		this.cancelCountdown();
		if (!next) return;
		goto(`/watch/${next.videoId}?list=${encodeURIComponent(next.playlistId)}`);
	}

	togglePlay() {
		if (!this.instance || !this.ready) return;
		if (this.playing) {
			if (this.instance.supports('method', 'pause')) this.instance.pause();
		} else if (this.instance.supports('method', 'play')) {
			this.instance.play();
		}
	}

	pause() {
		if (this.instance && this.ready && this.instance.supports('method', 'pause')) {
			this.instance.pause();
		}
	}

	seekTo(seconds: number) {
		if (!this.instance || !this.canSeek) return;
		const max = this.duration > 0 ? this.duration : Infinity;
		const next = Math.max(0, Math.min(max, seconds));
		this.currentTime = next;
		this.instance.setCurrentTime(next);
	}

	seekBy(deltaSeconds: number) {
		this.seekTo(this.currentTime + deltaSeconds);
	}

	seekToPercent(percent: number) {
		if (this.duration <= 0) return;
		this.seekTo(this.duration * Math.max(0, Math.min(1, percent)));
	}

	setVolume(value: number) {
		if (!this.instance || !this.canVolume) return;
		const clamped = Math.max(0, Math.min(100, Math.round(value)));
		this.volume = clamped;
		this.instance.setVolume(clamped);
		if (clamped > 0 && this.muted && this.canMute) {
			this.muted = false;
			this.instance.unmute();
		}
	}

	adjustVolume(delta: number) {
		this.setVolume(this.volume + delta);
	}

	toggleMute() {
		if (!this.instance || !this.canMute) return;
		if (this.muted) {
			this.muted = false;
			this.instance.unmute();
		} else {
			this.muted = true;
			this.instance.mute();
		}
	}

	toggleLoop() {
		if (!this.instance || !this.canLoop) return;
		const next = !this.loop;
		this.loop = next;
		this.instance.setLoop(next);
		if (next) this.cancelCountdown();
	}

	play(track: ActiveTrack) {
		if (this.track && this.track.videoId !== track.videoId) {
			this.persistProgress(this.track.videoId, this.currentTime, this.duration);
		}
		this.track = track;
		this.docked = false;
		this.attachedSrc = '';
		this.resumedForVideoId = '';
		this.lastSavedAt = 0;
		this.lastPersistedVideoId = '';
		this.lastPersistedSecond = -1;
		this.nextTrack = null;
		this.resetPlaybackState();
	}

	dock() {
		if (this.track) {
			this.docked = true;
			this.slotEl = null;
		}
	}

	close() {
		if (this.track) {
			this.persistProgress(this.track.videoId, this.currentTime, this.duration);
		}
		this.attachGen += 1;
		this.instance = null;
		this.attachedSrc = '';
		this.track = null;
		this.nextTrack = null;
		this.docked = false;
		this.slotEl = null;
		this.lastPersistedVideoId = '';
		this.lastPersistedSecond = -1;
		this.resetPlaybackState();
	}
}

export const [getMiniPlayer, setMiniPlayer] = createContext<MiniPlayerState>();
