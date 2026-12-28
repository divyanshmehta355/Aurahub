declare module 'player.js' {
	export type PlayerEventName =
		'ready' | 'play' | 'pause' | 'ended' | 'timeupdate' | 'progress' | 'error';

	export type PlayerMethodName =
		| 'play'
		| 'pause'
		| 'getPaused'
		| 'mute'
		| 'unmute'
		| 'getMuted'
		| 'setVolume'
		| 'getVolume'
		| 'getDuration'
		| 'setCurrentTime'
		| 'getCurrentTime'
		| 'setLoop'
		| 'getLoop'
		| 'addEventListener'
		| 'removeEventListener';

	export interface TimeUpdateData {
		seconds: number;
		duration: number;
	}

	export interface ProgressData {
		percent: number;
	}

	export class Player {
		elem: HTMLIFrameElement;
		origin: string;
		isReady: boolean;
		events: string[];
		methods: string[];

		constructor(elem: HTMLIFrameElement | string, options?: Record<string, unknown>);

		on(event: 'ready', callback: () => void, ctx?: unknown): boolean;
		on(event: 'play' | 'pause' | 'ended', callback: () => void, ctx?: unknown): boolean;
		on(event: 'timeupdate', callback: (data: TimeUpdateData) => void, ctx?: unknown): boolean;
		on(event: 'progress', callback: (data: ProgressData) => void, ctx?: unknown): boolean;
		on(event: 'error', callback: (data: unknown) => void, ctx?: unknown): boolean;
		on(event: string, callback: (...args: unknown[]) => void, ctx?: unknown): boolean;

		off(event: string, callback?: (...args: unknown[]) => void): boolean;
		supports(evtOrMethod: 'method' | 'event', names: string | string[]): boolean;

		play(): void;
		pause(): void;
		getPaused(callback: (paused: boolean) => void): void;
		mute(): void;
		unmute(): void;
		getMuted(callback: (muted: boolean) => void): void;
		setVolume(value: number): void;
		getVolume(callback: (volume: number) => void): void;
		getDuration(callback: (duration: number) => void): void;
		setCurrentTime(seconds: number): void;
		getCurrentTime(callback: (seconds: number) => void): void;
		setLoop(loop: boolean): void;
		getLoop(callback: (loop: boolean) => void): void;
	}

	const playerjs: {
		Player: typeof Player;
		EVENTS: Record<string, string>;
		METHODS: Record<string, string>;
	};

	export default playerjs;
}
