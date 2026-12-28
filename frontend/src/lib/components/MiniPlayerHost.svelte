<script lang="ts">
	import { onMount } from 'svelte';
	import { Maximize2, Pause, Play, Repeat, SkipForward, Volume2, VolumeX, X } from 'lucide-svelte';
	import { formatPlayerTime, getMiniPlayer } from '#lib/player.svelte';

	const player = getMiniPlayer();

	onMount(() => {
		const flush = () => player.flushProgress(true);
		const onVisibility = () => {
			if (document.visibilityState === 'hidden') flush();
		};
		window.addEventListener('pagehide', flush);
		document.addEventListener('visibilitychange', onVisibility);
		return () => {
			window.removeEventListener('pagehide', flush);
			document.removeEventListener('visibilitychange', onVisibility);
		};
	});

	let iframeEl = $state<HTMLIFrameElement | null>(null);
	let rect = $state<{ top: number; left: number; width: number; height: number } | null>(null);

	function measure() {
		const el = player.slotEl;
		if (!el || player.docked) {
			rect = null;
			return;
		}
		const r = el.getBoundingClientRect();
		rect = {
			top: r.top,
			left: r.left,
			width: r.width,
			height: r.height
		};
	}

	$effect(() => {
		const el = iframeEl;
		const src = player.track?.embedUrl;
		if (el && src) {
			player.attachIframe(el, src);
		}
	});

	$effect(() => {
		const el = player.slotEl;
		const isDocked = player.docked;
		if (!el || isDocked || typeof window === 'undefined') {
			rect = null;
			return;
		}

		measure();
		const observer = new ResizeObserver(measure);
		observer.observe(el);
		window.addEventListener('scroll', measure, { passive: true });
		window.addEventListener('resize', measure, { passive: true });

		return () => {
			observer.disconnect();
			window.removeEventListener('scroll', measure);
			window.removeEventListener('resize', measure);
		};
	});

	function handleSeekClick(e: MouseEvent) {
		if (!player.canSeek || player.duration <= 0) return;
		const bar = e.currentTarget as HTMLDivElement;
		const bounds = bar.getBoundingClientRect();
		if (bounds.width <= 0) return;
		const pct = (e.clientX - bounds.left) / bounds.width;
		player.seekToPercent(pct);
	}

	let isDockedView = $derived(player.docked || !rect || !player.slotEl);
	let watchHref = $derived(
		player.track
			? `/watch/${player.track.videoId}${player.track.playlistId ? `?list=${encodeURIComponent(player.track.playlistId)}` : ''}`
			: '/'
	);
	let progressPct = $derived(
		player.duration > 0
			? Math.min(100, Math.max(0, (player.currentTime / player.duration) * 100))
			: 0
	);
</script>

{#if player.track}
	<!-- Single persistent iframe container: never reparented so Streamtape playback continues across navigation -->
	<div
		class={isDockedView
			? 'fixed right-3 bottom-16 z-40 w-[min(300px,calc(100vw-1.5rem))] overflow-hidden rounded-[6px] border border-[var(--border)] bg-[var(--surface)] [view-transition-name:mini-player] sm:w-[360px] md:bottom-4'
			: 'fixed z-20 overflow-hidden rounded-[6px] bg-[#0a0b0d] [view-transition-name:mini-player]'}
		style={!isDockedView && rect
			? `top: ${rect.top}px; left: ${rect.left}px; width: ${rect.width}px; height: ${rect.height}px;`
			: undefined}
	>
		{#if isDockedView}
			<div
				class="flex h-8 items-center gap-1 border-b border-[var(--border)] bg-[var(--bg)] px-1.5"
			>
				{#if player.ready && player.canPlayPause}
					<button
						type="button"
						onclick={() => player.togglePlay()}
						class="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[6px] text-[var(--text)] hover:bg-[var(--surface)]"
						title={player.playing ? 'Pause' : 'Play'}
						aria-label={player.playing ? 'Pause video' : 'Play video'}
					>
						{#if player.playing}
							<Pause class="h-3.5 w-3.5" />
						{:else}
							<Play class="h-3.5 w-3.5" />
						{/if}
					</button>
				{/if}
				{#if player.ready && player.canMute}
					<button
						type="button"
						onclick={() => player.toggleMute()}
						class="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[6px] text-[var(--text-2)] hover:bg-[var(--surface)] hover:text-[var(--text)]"
						title={player.muted ? 'Unmute' : 'Mute'}
						aria-label={player.muted ? 'Unmute video' : 'Mute video'}
					>
						{#if player.muted || player.volume === 0}
							<VolumeX class="h-3.5 w-3.5" />
						{:else}
							<Volume2 class="h-3.5 w-3.5" />
						{/if}
					</button>
				{/if}
				{#if player.ready && player.canLoop}
					<button
						type="button"
						onclick={() => player.toggleLoop()}
						class="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--surface)] {player.loop
							? 'text-[var(--accent)]'
							: 'text-[var(--text-2)] hover:text-[var(--text)]'}"
						title={player.loop ? 'Disable loop' : 'Loop video'}
						aria-label={player.loop ? 'Disable loop' : 'Loop video'}
					>
						<Repeat class="h-3.5 w-3.5" />
					</button>
				{/if}
				<a
					href={watchHref}
					class="min-w-0 flex-1 truncate px-1 text-xs font-medium text-[var(--text)] hover:text-[var(--accent)]"
					title={player.track.title}
				>
					{player.track.title}
				</a>
				{#if player.ready && player.duration > 0}
					<span
						class="hidden shrink-0 pr-1 text-[10px] text-[var(--text-2)] tabular-nums sm:inline"
					>
						{formatPlayerTime(player.currentTime)} / {formatPlayerTime(player.duration)}
					</span>
				{/if}
				{#if player.nextTrack}
					<button
						type="button"
						onclick={() => player.playNextNow()}
						class="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[6px] text-[var(--text-2)] hover:bg-[var(--surface)] hover:text-[var(--text)]"
						title={`Next: ${player.nextTrack.title}`}
						aria-label="Play next in playlist"
					>
						<SkipForward class="h-3.5 w-3.5" />
					</button>
				{/if}
				<a
					href={watchHref}
					class="flex h-6 w-6 shrink-0 items-center justify-center rounded-[6px] text-[var(--text-2)] hover:bg-[var(--surface)] hover:text-[var(--text)]"
					title="Back to watch page"
					aria-label="Expand mini player"
				>
					<Maximize2 class="h-3.5 w-3.5" />
				</a>
				<button
					type="button"
					onclick={() => player.close()}
					class="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[6px] text-[var(--text-2)] hover:bg-[var(--surface)] hover:text-[var(--text)]"
					title="Close mini player"
					aria-label="Close mini player"
				>
					<X class="h-3.5 w-3.5" />
				</button>
			</div>

			{#if player.countdown !== null && player.nextTrack}
				<div
					class="flex items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-[11px] text-[var(--text)]"
				>
					<span class="min-w-0 truncate tabular-nums">
						Next in {player.countdown}s: {player.nextTrack.title}
					</span>
					<div class="flex shrink-0 items-center gap-1.5">
						<button
							type="button"
							onclick={() => player.cancelCountdown()}
							class="cursor-pointer text-[var(--text-2)] hover:text-[var(--text)]"
						>
							Cancel
						</button>
						<button
							type="button"
							onclick={() => player.playNextNow()}
							class="cursor-pointer font-semibold text-[var(--accent)] hover:underline"
						>
							Play
						</button>
					</div>
				</div>
			{/if}

			{#if player.ready && player.duration > 0}
				<div
					role="slider"
					tabindex={player.canSeek ? 0 : -1}
					aria-label="Seek video"
					aria-valuemin={0}
					aria-valuemax={Math.round(player.duration)}
					aria-valuenow={Math.round(player.currentTime)}
					onclick={handleSeekClick}
					onkeydown={(e) => {
						if (!player.canSeek) return;
						if (e.key === 'ArrowLeft') player.seekBy(-5);
						else if (e.key === 'ArrowRight') player.seekBy(5);
					}}
					class="relative h-1.5 w-full bg-[var(--border)] {player.canSeek
						? 'cursor-pointer'
						: 'cursor-default'}"
				>
					{#if player.bufferedPercent > 0}
						<div
							class="absolute inset-y-0 left-0 bg-[var(--text-2)]/35"
							style="width: {player.bufferedPercent}%"
						></div>
					{/if}
					<div
						class="absolute inset-y-0 left-0 bg-[var(--accent)]"
						style="width: {progressPct}%"
					></div>
				</div>
			{/if}
		{/if}

		<div class={isDockedView ? 'aspect-video w-full bg-[#0a0b0d]' : 'h-full w-full bg-[#0a0b0d]'}>
			<iframe
				bind:this={iframeEl}
				src={player.track.embedUrl}
				class="h-full w-full border-0"
				allowfullscreen
				allow="accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture"
				title={player.track.title || 'Video player'}
			></iframe>
		</div>
	</div>
{/if}
