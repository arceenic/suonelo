use super::{
    super::{Ladder, TransformWorker},
    fixtures::Fixture,
};
use serde_json::json;
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(super) fn measure(fixtures: &[Fixture], _root: &Path) -> serde_json::Value {
    let transfers = crate::media::tests::DownloadLoad::start();
    let playback = crate::player::artwork_qualification::SoftwarePlayback::start();
    let mut worker = TransformWorker::default();
    let mut timings = Vec::new();
    let mut failures = Vec::new();
    for fixture in fixtures {
        for ladder in [Ladder::Album, Ladder::Playlist] {
            for _ in 0..3 {
                let set = worker
                    .transform(
                        &fixture.bytes,
                        fixture.class,
                        ladder,
                        &CancellationToken::new(),
                    )
                    .unwrap();
                if set.timings.total_ms > 250.0 {
                    failures.push(format!(
                        "{}:{}:{:.3}ms",
                        fixture.name,
                        ladder.key(),
                        set.timings.total_ms
                    ));
                }
                timings.push(
                    json!({"input":fixture.name,"ladder":ladder.key(),"timings":set.timings}),
                );
            }
        }
    }
    let transfers = transfers.finish();
    let playback = playback.finish();
    json!({"softwarePlayback":playback,"transfers":transfers,"artworkSamples":timings,"over250ms":failures})
}
