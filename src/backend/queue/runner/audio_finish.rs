use super::audio::append_reason;
use super::{complete, update_file};
use crate::queue::{
    Extra, Job, TrackLyricsDto, TrackLyricsState,
    dto::quality_label,
    planning::{lyric_file, refresh_cover_warnings},
    scheduler::RunTask,
};
use crate::{
    app::App,
    media::{AudioOutput, LyricsMode, MediaError},
    qobuz::{Credentials, LyricsSource, ResolvedTrack},
    search::activity::Credit,
};

pub(super) fn finish_audio(
    job: &mut Job,
    task: &RunTask,
    account: &Credentials,
    index: usize,
    output: AudioOutput,
    audio_size: Option<u64>,
) {
    let id = task.file_id(index);
    let Some(track) = task.plan.tracks.get(index) else {
        return;
    };
    #[cfg(not(target_os = "macos"))]
    let is_preview = account.access_mode.is_preview();
    #[cfg(target_os = "macos")]
    let is_preview = {
        let _ = account;
        output.is_preview
    };
    let quality = if is_preview {
        "MP3 preview".into()
    } else {
        quality_label(&output.quality)
    };
    let lyrics_id = lyric_file(job, index);
    let lyrics_dto = embedded_lyrics(
        task.settings.output.lyrics_mode,
        output.lyrics_source,
        output.lyrics_timed,
        output.warning.as_ref(),
        lyrics_id,
    );
    update_file(job, id, |file| {
        complete(file, output.path.clone(), Some(quality), audio_size);
        file.reused = output.reused;
        file.lyrics = lyrics_dto;
        if let Some(warning) = &output.cover_warning {
            append_reason(file, &warning.message);
        }
    });
    apply_cover_outcome(job, task, index, &track.album_id, &output);
    job.paths.insert(index, output.path.clone());
    job.pinned.insert(track.album_id.clone(), output.layout);
    refresh_cover_warnings(job, &task.plan, &track.album_id);
    if let Some(lyrics_id) = lyrics_id {
        job.insert_extra(
            lyrics_id,
            Extra::Lyrics {
                track: index,
                audio: output.path,
            },
        );
    }
}

fn apply_cover_outcome(
    job: &mut Job,
    task: &RunTask,
    index: usize,
    album_id: &str,
    output: &AudioOutput,
) {
    let id = task.file_id(index);
    if task.settings.output.download_cover_art
        && task.settings.output.embed_cover_art
        && !output.cover_embedded
    {
        job.missing_embedded.insert(index);
        update_file(job, id, |file| {
            append_reason(file, "Embedded artwork is missing.");
        });
    } else if output.cover_embedded {
        job.missing_embedded.remove(&index);
    }
    let cover_dir = output.layout.cover_dir.clone().unwrap_or_default();
    let cover_key = (album_id.to_owned(), cover_dir);
    if output.cover_path.is_none()
        && let Some(warning) = &output.cover_warning
    {
        job.artwork_failures.insert(cover_key, warning.clone());
    } else {
        job.artwork_failures.remove(&cover_key);
    }
}

fn embedded_lyrics(
    mode: LyricsMode,
    source: Option<LyricsSource>,
    timed: Option<bool>,
    warning: Option<&MediaError>,
    lyrics_id: Option<u64>,
) -> Option<TrackLyricsDto> {
    match mode {
        LyricsMode::Off => None,
        LyricsMode::External => Some(TrackLyricsDto::pending(lyrics_id)),
        LyricsMode::Embed => Some(match source {
            Some(source) => TrackLyricsDto {
                state: TrackLyricsState::Ready,
                file_id: None,
                path: None,
                source: Some(source),
                timed,
                reason: None,
            },
            None => match warning {
                Some(warn) if warn.code != "lyrics_unavailable" => TrackLyricsDto {
                    state: TrackLyricsState::Failed,
                    file_id: None,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some(warn.message.clone()),
                },
                _ => TrackLyricsDto {
                    state: TrackLyricsState::Unavailable,
                    file_id: None,
                    path: None,
                    source: None,
                    timed: None,
                    reason: Some("Lyrics unavailable".into()),
                },
            },
        }),
    }
}

pub(super) fn record_audio_activity(
    app: &App,
    task: &RunTask,
    track: &ResolvedTrack,
    result: &Result<AudioOutput, MediaError>,
) {
    let current = {
        let state = app.state();
        state.account_epoch == task.account_epoch
            && state.queue.jobs.get(&task.id).is_some_and(|job| {
                job.generation == task.generation
                    && (job.suspended || app.lifecycle.current(task.lifecycle_cycle))
            })
    };
    if !current {
        return;
    }
    if let Ok(output) = result
        && let Some(at) = output.finalized_at
        && let Some(credit) = Credit::from_track(track, task.kind)
    {
        // Successful publication produced a verified file and receipt. The
        // profile cutoff still rejects finalization events older than a reset.
        let _ = app.storage.record_search_activity([&credit], 2, at);
    }
}
