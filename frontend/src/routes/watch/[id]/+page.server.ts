import { error } from '@sveltejs/kit';
import { PUBLIC_API_URL } from '$app/env/public';
import type { PageServerLoad } from './$types';

export const ssr = true;

interface StreamedComment {
	id?: string;
	_id?: string;
	content?: string;
	text?: string;
	createdAt?: string;
	created_at?: string;
	authorId?: string;
	author?: { id?: string; _id?: string; username?: string; avatar?: string };
	user?: { id?: string; _id?: string; username?: string; avatar?: string };
}

interface StreamedSuggestionsPage {
	videos?: Array<{
		id: string;
		fileId?: string;
		title: string;
		isShort?: boolean;
		duration?: number;
		views?: number;
		thumbnailUrl?: string;
		category?: string;
		createdAt?: string;
		created_at?: string;
		uploader?: { username?: string; avatar?: string };
		uploader_username?: string;
		uploader_avatar?: string;
	}>;
	currentPage: number;
	totalPages: number;
}

export const load: PageServerLoad = async ({ params, locals, cookies, fetch, setHeaders }) => {
	// In local dev without an absolute PUBLIC_API_URL, fall back cleanly to client-side /api fetches.
	if (!PUBLIC_API_URL || !/^https?:\/\//.test(PUBLIC_API_URL)) {
		return {
			video: null,
			comments: null as Promise<StreamedComment[]> | null,
			suggestions: null as Promise<StreamedSuggestionsPage | null> | null
		};
	}

	const jwtCookie = cookies.get('jwt');
	const headers: Record<string, string> = {};
	if (jwtCookie) {
		headers['Authorization'] = `Bearer ${jwtCookie}`;
	}

	const res = await fetch(`${PUBLIC_API_URL}/videos/${encodeURIComponent(params.id)}`, {
		headers
	});

	if (res.status === 404) {
		error(404, 'Video not found');
	}
	if (res.status === 403) {
		error(403, 'This video is restricted');
	}
	if (!res.ok) {
		error(res.status, 'Failed to load video');
	}

	const video = await res.json();

	// Never CDN-cache authenticated, 18+, or non-public video responses.
	const isPrivateOrSensitive =
		!!locals.user || !!jwtCookie || !!video?.isAdult || video?.visibility !== 'public';
	setHeaders({
		'Cache-Control': isPrivateOrSensitive
			? 'private, no-store'
			: 'public, s-maxage=30, stale-while-revalidate=60'
	});

	const resolvedId = video?.id || params.id;

	// Stream non-critical data so the player, title, and OG tags flush immediately.
	const comments: Promise<StreamedComment[]> = fetch(
		`${PUBLIC_API_URL}/comments/${encodeURIComponent(resolvedId)}`,
		{ headers }
	)
		.then(async (r) => {
			if (!r.ok) return [];
			const json = (await r.json()) as { comments?: StreamedComment[]; data?: StreamedComment[] };
			return json.comments || json.data || [];
		})
		.catch(() => []);

	const suggestions: Promise<StreamedSuggestionsPage | null> = fetch(
		`${PUBLIC_API_URL}/videos/suggestions?exclude=${encodeURIComponent(resolvedId)}&limit=10&page=1`,
		{ headers }
	)
		.then(async (r) => (r.ok ? ((await r.json()) as StreamedSuggestionsPage) : null))
		.catch(() => null);

	return {
		video,
		comments,
		suggestions
	};
};
