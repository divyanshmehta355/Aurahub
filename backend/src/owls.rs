//! Owls — background workers (views flusher, OpenSearch indexer, batch uploader, auto-refresher).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use krafka::consumer::GroupProtocol;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use uuid::Uuid;

const BATCH_UPLOAD_CONCURRENCY: usize = 6;
const MAX_PENDING_USERS: usize = 5_000;
const MAX_WORKER_RETRIES: u32 = 3;

use crate::courier::{
    BatchUploadJobEvent, GROUP_BATCH_UPLOAD_JOBS, GROUP_OPENSEARCH_INDEXER, GROUP_VIEWS_FLUSHER,
    TOPIC_BATCH_UPLOAD_JOBS, TOPIC_VIDEO_LIFECYCLE, TOPIC_VIDEO_VIEWS, VideoLifecycleEvent,
    VideoViewEvent,
};
use crate::heart::AppState;
use crate::lantern::VideoDocument;
use crate::stream_buddy::{poll_remote_upload, trigger_remote_upload};
use crate::vault::invalidate_feed_cache;

/// Spawns all background Kafka workers and the periodic auto-refresh scheduler.
/// Returns join handles for the Kafka consumers so shutdown can call `consumer.close()`.
pub fn spawn_all(state: AppState, shutdown: watch::Receiver<bool>) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    if state.courier.is_some() {
        let (s1, rx1) = (state.clone(), shutdown.clone());
        handles.push(tokio::spawn(
            async move { run_views_flusher(s1, rx1).await },
        ));

        let (s2, rx2) = (state.clone(), shutdown.clone());
        handles.push(tokio::spawn(async move {
            run_opensearch_indexer(s2, rx2).await
        }));

        let (s3, rx3) = (state.clone(), shutdown.clone());
        handles.push(tokio::spawn(async move {
            run_batch_upload_worker(s3, rx3).await
        }));
    }

    let s4 = state;
    tokio::spawn(async move { run_auto_refresh_scheduler(s4, shutdown).await });
    handles
}

async fn flush_views(
    db: &sqlx::PgPool,
    pending_counts: &mut HashMap<Uuid, i32>,
    pending_users: &mut HashSet<(Uuid, Uuid)>,
) {
    let counts = std::mem::take(pending_counts);
    if !counts.is_empty() {
        // Sort by video_id to ensure deterministic lock ordering and avoid deadlocks.
        let mut sorted_counts: Vec<(Uuid, i32)> = counts.into_iter().collect();
        sorted_counts.sort_unstable_by_key(|(vid, _)| *vid);
        let (vids, deltas): (Vec<Uuid>, Vec<i32>) = sorted_counts.iter().copied().unzip();

        if let Err(err) = sqlx::query(
            "UPDATE videos v SET views = v.views + d.delta
             FROM unnest($1::uuid[], $2::int[]) AS d(id, delta)
             WHERE v.id = d.id",
        )
        .bind(&vids)
        .bind(&deltas)
        .execute(db)
        .await
        {
            warn!(
                "[ViewsFlusher] Failed to batch flush view counts ({} videos): {err}",
                sorted_counts.len()
            );
            for (vid, delta) in sorted_counts {
                if pending_counts.len() < MAX_PENDING_USERS || pending_counts.contains_key(&vid) {
                    *pending_counts.entry(vid).or_insert(0) += delta;
                }
            }
        }
    }

    let users = std::mem::take(pending_users);
    if !users.is_empty() {
        // Sort by (user_id, video_id) to ensure deterministic lock ordering.
        let mut sorted_users: Vec<(Uuid, Uuid)> = users.into_iter().collect();
        sorted_users.sort_unstable();
        let (uids, vids): (Vec<Uuid>, Vec<Uuid>) = sorted_users.iter().copied().unzip();

        let act_res = sqlx::query(
            "INSERT INTO user_activities (user_id, video_id, interaction_type)
             SELECT u.uid, u.vid, 'view'::interaction_type
             FROM unnest($1::uuid[], $2::uuid[]) AS u(uid, vid)
             ON CONFLICT (user_id, video_id, interaction_type) DO UPDATE SET updated_at = CURRENT_TIMESTAMP",
        )
        .bind(&uids)
        .bind(&vids)
        .execute(db)
        .await;
        let hist_res = sqlx::query(
            "INSERT INTO watch_history (user_id, video_id)
             SELECT u.uid, u.vid
             FROM unnest($1::uuid[], $2::uuid[]) AS u(uid, vid)
             ON CONFLICT (user_id, video_id) DO UPDATE SET updated_at = CURRENT_TIMESTAMP",
        )
        .bind(&uids)
        .bind(&vids)
        .execute(db)
        .await;
        if let Err(err) = act_res.and(hist_res) {
            warn!(
                "[ViewsFlusher] Failed to batch flush view history ({} pairs): {err}",
                sorted_users.len()
            );
            for pair in sorted_users {
                if pending_users.len() < MAX_PENDING_USERS {
                    pending_users.insert(pair);
                }
            }
        }
    }
}

async fn run_views_flusher(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let (Some(courier), Some(db)) = (&state.courier, &state.db) else {
        return;
    };
    let Ok(consumer) = courier
        .kafka
        .consumer(GROUP_VIEWS_FLUSHER)
        .group_protocol(GroupProtocol::Classic)
        .build()
        .await
    else {
        warn!("[ViewsFlusher] Failed to build Kafka consumer");
        return;
    };
    if let Err(err) = consumer.subscribe([TOPIC_VIDEO_VIEWS]).await {
        warn!("[ViewsFlusher] Failed to subscribe: {err}");
        let _ = consumer.close().await;
        return;
    }
    info!("[ViewsFlusher] Listening on {TOPIC_VIDEO_VIEWS} (group: {GROUP_VIEWS_FLUSHER})");

    let mut pending_counts: HashMap<Uuid, i32> = HashMap::new();
    let mut pending_users: HashSet<(Uuid, Uuid)> = HashSet::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(5));

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = ticker.tick() => {
                if pending_counts.is_empty() && pending_users.is_empty() {
                    continue;
                }
                flush_views(db, &mut pending_counts, &mut pending_users).await;
            }
            msg = consumer.recv() => {
                match msg {
                    Ok(Some(rec)) => {
                        if let Some(raw) = rec.value_str()
                            && let Ok(ev) = serde_json::from_str::<VideoViewEvent>(raw)
                            && let Ok(vid) = Uuid::parse_str(&ev.video_id)
                        {
                            if pending_counts.len() < MAX_PENDING_USERS || pending_counts.contains_key(&vid) {
                                *pending_counts.entry(vid).or_insert(0) += 1;
                            }
                            if let Ok(uid) = Uuid::parse_str(&ev.user_id)
                                && pending_users.len() < MAX_PENDING_USERS
                            {
                                pending_users.insert((uid, vid));
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        warn!("[ViewsFlusher] recv error: {err}");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        }
    }
    if !pending_counts.is_empty() || !pending_users.is_empty() {
        flush_views(db, &mut pending_counts, &mut pending_users).await;
    }
    let _ = consumer.close().await;
}

async fn run_opensearch_indexer(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let (Some(courier), Some(db), Some(os)) = (&state.courier, &state.db, &state.opensearch) else {
        return;
    };
    let Ok(consumer) = courier
        .kafka
        .consumer(GROUP_OPENSEARCH_INDEXER)
        .group_protocol(GroupProtocol::Classic)
        .build()
        .await
    else {
        warn!("[OpenSearchIndexer] Failed to build Kafka consumer");
        return;
    };
    if let Err(err) = consumer.subscribe([TOPIC_VIDEO_LIFECYCLE]).await {
        warn!("[OpenSearchIndexer] Failed to subscribe: {err}");
        let _ = consumer.close().await;
        return;
    }
    info!("[OpenSearchIndexer] Listening on {TOPIC_VIDEO_LIFECYCLE}");

    loop {
        let msg = tokio::select! {
            _ = shutdown.changed() => break,
            m = consumer.recv() => m,
        };
        match msg {
            Ok(Some(rec)) => {
                let Some(raw) = rec.value_str() else { continue };
                let Ok(ev) = serde_json::from_str::<VideoLifecycleEvent>(raw) else {
                    continue;
                };
                if ev.action == "deleted" {
                    let mut backoff = Duration::from_millis(250);
                    for attempt in 1..=MAX_WORKER_RETRIES {
                        match os.delete_video(&ev.video_id).await {
                            Ok(()) => break,
                            Err(err) if attempt < MAX_WORKER_RETRIES => {
                                warn!(
                                    "[OpenSearchIndexer] delete retry {attempt}/{MAX_WORKER_RETRIES} for {}: {err}",
                                    ev.video_id
                                );
                                tokio::time::sleep(backoff).await;
                                backoff *= 2;
                            }
                            Err(err) => {
                                warn!(
                                    "[OpenSearchIndexer] delete failed permanently for {}: {err}",
                                    ev.video_id
                                );
                            }
                        }
                    }
                    continue;
                }
                let Ok(vid) = Uuid::parse_str(&ev.video_id) else {
                    continue;
                };
                let row = sqlx::query_as::<
                    _,
                    (
                        Uuid,
                        String,
                        String,
                        Option<String>,
                        Option<String>,
                        Option<Vec<String>>,
                        Option<String>,
                        Option<i32>,
                        Option<bool>,
                        Option<bool>,
                        Option<String>,
                        Uuid,
                        Option<String>,
                        Option<DateTime<Utc>>,
                    ),
                >(
                    "SELECT v.id, v.file_id, v.title, v.description, v.category, v.tags, v.thumbnail_url,
                            v.views, v.is_short, v.is_adult, v.visibility::text, v.uploader_id,
                            u.username, v.created_at
                     FROM videos v LEFT JOIN users u ON u.id = v.uploader_id
                     WHERE v.id = $1",
                )
                .bind(vid)
                .fetch_optional(db)
                .await;
                if let Ok(Some(r)) = row {
                    let doc = VideoDocument {
                        id: r.0.to_string(),
                        file_id: r.1,
                        title: r.2,
                        description: r.3.unwrap_or_default(),
                        category: r.4.unwrap_or_default(),
                        tags: r.5.unwrap_or_default(),
                        thumbnail_url: r.6.unwrap_or_default(),
                        views: r.7.unwrap_or(0),
                        is_short: r.8.unwrap_or(false),
                        is_adult: r.9.unwrap_or(false),
                        visibility: r.10.unwrap_or_else(|| "public".to_string()),
                        uploader_id: r.11.to_string(),
                        uploader_username: r.12.unwrap_or_default(),
                        created_at: r.13,
                    };
                    let mut backoff = Duration::from_millis(250);
                    for attempt in 1..=MAX_WORKER_RETRIES {
                        match os.index_video(&doc).await {
                            Ok(()) => break,
                            Err(err) if attempt < MAX_WORKER_RETRIES => {
                                warn!(
                                    "[OpenSearchIndexer] index retry {attempt}/{MAX_WORKER_RETRIES} for {}: {err}",
                                    doc.id
                                );
                                tokio::time::sleep(backoff).await;
                                backoff *= 2;
                            }
                            Err(err) => {
                                warn!(
                                    "[OpenSearchIndexer] index failed permanently for {}: {err}",
                                    doc.id
                                );
                            }
                        }
                    }
                } else if let Err(err) = row {
                    warn!("[OpenSearchIndexer] DB query failed for {vid}: {err}");
                }
            }
            Ok(None) => break,
            Err(err) => {
                warn!("[OpenSearchIndexer] recv error: {err}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    let _ = consumer.close().await;
}

async fn run_batch_upload_worker(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let Some(courier) = state.courier.clone() else {
        return;
    };
    if state.db.is_none() {
        return;
    }
    let Ok(consumer) = courier
        .kafka
        .consumer(GROUP_BATCH_UPLOAD_JOBS)
        .group_protocol(GroupProtocol::Classic)
        .build()
        .await
    else {
        warn!("[BatchUploadWorker] Failed to build Kafka consumer");
        return;
    };
    if let Err(err) = consumer.subscribe([TOPIC_BATCH_UPLOAD_JOBS]).await {
        warn!("[BatchUploadWorker] Failed to subscribe: {err}");
        let _ = consumer.close().await;
        return;
    }
    info!(
        "[BatchUploadWorker] Listening on {TOPIC_BATCH_UPLOAD_JOBS} (concurrency: {BATCH_UPLOAD_CONCURRENCY})"
    );

    let sem = Arc::new(Semaphore::new(BATCH_UPLOAD_CONCURRENCY));

    loop {
        let msg = tokio::select! {
            _ = shutdown.changed() => break,
            m = consumer.recv() => m,
        };
        match msg {
            Ok(Some(rec)) => {
                let Some(raw) = rec.value_str() else { continue };
                let Ok(job) = serde_json::from_str::<BatchUploadJobEvent>(raw) else {
                    continue;
                };
                // Spawn immediately so consumer.recv() keeps polling and never trips max.poll.interval.ms.
                let state_job = state.clone();
                let sem_job = sem.clone();
                tokio::spawn(async move {
                    let Ok(_permit) = sem_job.acquire_owned().await else {
                        return;
                    };
                    process_batch_job(state_job, job).await;
                });
            }
            Ok(None) => break,
            Err(err) => {
                warn!("[BatchUploadWorker] recv error: {err}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    let _ = consumer.close().await;
}

async fn process_batch_job(state: AppState, job: BatchUploadJobEvent) {
    let (Some(courier), Some(db)) = (&state.courier, &state.db) else {
        return;
    };
    let Ok(user_id) = Uuid::parse_str(&job.user_id) else {
        return;
    };
    let folder = &state.config.upload_folder_id;
    let remote_id = match trigger_remote_upload(&job.video_url, folder).await {
        Ok(id) => id,
        Err(err) => {
            warn!(
                "[BatchUploadWorker] Trigger failed for {}: {err}",
                job.job_id
            );
            return;
        }
    };
    let link_id = match poll_remote_upload(&remote_id, Some(Duration::from_secs(600))).await {
        Ok(id) => id,
        Err(err) => {
            warn!("[BatchUploadWorker] Poll failed for {}: {err}", job.job_id);
            return;
        }
    };
    let vis = match job.visibility.as_str() {
        "private" => "private",
        "unlisted" => "unlisted",
        _ => "public",
    };
    let stream_url = format!("https://streamtape.com/e/{link_id}/");
    let mut saved = Err(sqlx::Error::RowNotFound);
    for attempt in 1..=MAX_WORKER_RETRIES {
        saved = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO videos (title, file_id, category, visibility, uploader_id, is_short, is_adult, streamtape_url, streamtape_status)
             VALUES ($1, $2, $3, $4::video_visibility, $5, $6, $7, $8, 'active'::streamtape_status)
             ON CONFLICT (file_id) DO UPDATE SET updated_at = videos.updated_at
             RETURNING id",
        )
        .bind(&job.title)
        .bind(&link_id)
        .bind((!job.category.is_empty()).then_some(job.category.clone()))
        .bind(vis)
        .bind(user_id)
        .bind(job.is_short)
        .bind(job.is_adult)
        .bind(&stream_url)
        .fetch_one(db)
        .await;
        if saved.is_ok() {
            break;
        }
        if attempt < MAX_WORKER_RETRIES {
            warn!(
                "[BatchUploadWorker] DB insert retry {attempt}/{MAX_WORKER_RETRIES} for {}",
                job.job_id
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    match saved {
        Ok(vid) => {
            if let Ok(pid) = Uuid::parse_str(&job.playlist_id) {
                let _ = sqlx::query(
                    "INSERT INTO playlist_videos (playlist_id, video_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(pid)
                .bind(vid)
                .execute(db)
                .await;
            }
            invalidate_feed_cache(&state.cache).await;
            crate::tmdb::spawn_enrich_video(state.clone(), vid, job.title.clone(), job.is_adult);
            let vid_str = vid.to_string();
            let _ = courier
                .publish(
                    TOPIC_VIDEO_LIFECYCLE,
                    &vid_str,
                    &VideoLifecycleEvent {
                        action: "created".to_string(),
                        video_id: vid_str.clone(),
                        timestamp: Utc::now(),
                    },
                )
                .await;
            info!("[BatchUploadWorker] Saved video {vid_str} ({})", job.title);
        }
        Err(err) => {
            warn!(
                "[BatchUploadWorker] DB insert failed for {} ({link_id}): {err}",
                job.job_id
            );
        }
    }
}

async fn run_auto_refresh_scheduler(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(6 * 3600));
    ticker.tick().await; // skip immediate tick on startup
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = ticker.tick() => {
                if let Err(err) = run_auto_refresh_cycle(&state, Duration::from_secs(28 * 86400), 10).await {
                    warn!("[AutoRefresh] Scheduled cycle error: {err}");
                }
            }
        }
    }
}

/// Refreshes videos older than `older_than` by re-uploading via Streamtape remote upload.
pub async fn run_auto_refresh_cycle(
    state: &AppState,
    older_than: Duration,
    limit: i64,
) -> Result<usize, String> {
    let Some(db) = &state.db else {
        return Err("Database unavailable".to_string());
    };
    let cutoff = Utc::now()
        - chrono::Duration::from_std(older_than).unwrap_or_else(|_| chrono::Duration::days(28));
    let rows = sqlx::query_as::<_, (Uuid, String, i32)>(
        "SELECT id, file_id, COALESCE(clone_attempts, 0)
         FROM videos
         WHERE (last_refreshed_at < $1 OR last_refreshed_at IS NULL)
           AND (streamtape_status = 'active' OR streamtape_status IS NULL)
           AND COALESCE(clone_attempts, 0) < 5
         ORDER BY last_refreshed_at ASC NULLS FIRST
         LIMIT $2",
    )
    .bind(cutoff)
    .bind(limit.max(1))
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;

    let mut refreshed = 0usize;
    for (vid, file_id, attempts) in rows {
        let src_url = match crate::stream_buddy::resolve_streamtape_direct_url(&file_id).await {
            Ok(u) => u,
            Err(err) => {
                warn!("[AutoRefresh] Resolve failed for {file_id}: {err}");
                let _ = sqlx::query(
                    "UPDATE videos SET clone_attempts = clone_attempts + 1 WHERE id = $1",
                )
                .bind(vid)
                .execute(db)
                .await;
                if attempts + 1 >= 5 {
                    let _ = sqlx::query("UPDATE videos SET streamtape_status = 'dead'::streamtape_status WHERE id = $1")
                        .bind(vid)
                        .execute(db)
                        .await;
                }
                continue;
            }
        };

        let remote_id = match trigger_remote_upload(&src_url, &state.config.upload_folder_id).await
        {
            Ok(id) => id,
            Err(err) => {
                warn!("[AutoRefresh] Trigger failed for {file_id}: {err}");
                let _ = sqlx::query(
                    "UPDATE videos SET clone_attempts = clone_attempts + 1 WHERE id = $1",
                )
                .bind(vid)
                .execute(db)
                .await;
                continue;
            }
        };

        match poll_remote_upload(&remote_id, Some(Duration::from_secs(600))).await {
            Ok(new_id) => {
                let new_url = format!("https://streamtape.com/e/{new_id}/");
                if sqlx::query(
                    "UPDATE videos SET file_id = $2, streamtape_url = $3, last_refreshed_at = CURRENT_TIMESTAMP,
                     streamtape_status = 'active'::streamtape_status, clone_attempts = 0, updated_at = CURRENT_TIMESTAMP
                     WHERE id = $1",
                )
                .bind(vid)
                .bind(&new_id)
                .bind(&new_url)
                .execute(db)
                .await
                .is_ok()
                {
                    refreshed += 1;
                    let vid_str = vid.to_string();
                    if let Some(courier) = &state.courier {
                        let _ = courier
                            .publish(
                                TOPIC_VIDEO_LIFECYCLE,
                                &vid_str,
                                &VideoLifecycleEvent {
                                    action: "updated".to_string(),
                                    video_id: vid_str.clone(),
                                    timestamp: Utc::now(),
                                },
                            )
                            .await;
                    }
                }
            }
            Err(err) => {
                warn!("[AutoRefresh] Poll failed for {file_id}: {err}");
                let _ = sqlx::query(
                    "UPDATE videos SET clone_attempts = clone_attempts + 1 WHERE id = $1",
                )
                .bind(vid)
                .execute(db)
                .await;
            }
        }
    }

    Ok(refreshed)
}
