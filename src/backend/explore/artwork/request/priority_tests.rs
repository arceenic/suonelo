use super::{Work, join};
use crate::{
    explore::artwork::{Target, tests::app},
    qobuz::explore::ExploreItemKind,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn foreground_bypasses_reserved_background_lanes_and_join_promotion_wakes_pending_work() {
    let (_directory, app, _) = app();
    let target = Target::new(
        "https://static.qobuz.com/priority.png",
        ExploreItemKind::Album,
        true,
    )
    .unwrap();
    let admission = app.lifecycle.speculative_admission().unwrap();
    let cancel = CancellationToken::new();
    let (_, joined) = join(
        &app.explore_artwork,
        0,
        &target.source,
        false,
        true,
        &admission.cancel,
    )
    .unwrap();
    let joined = joined.unwrap();
    let work = Work {
        app: &app,
        target: &target,
        account: "account-a",
        epoch: 0,
        identity: joined.identity,
        foreground: &joined.foreground,
        hires: &joined.hires,
        admission: &admission,
        cancel: &cancel,
    };
    let background = app
        .explore_artwork
        .background_sources
        .acquire_many(3)
        .await
        .unwrap();
    let waiting = work.background_slot(&app.explore_artwork.background_sources);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut waiting)
            .await
            .is_err()
    );
    let (_, same_identity) = join(
        &app.explore_artwork,
        0,
        &target.source,
        true,
        true,
        &admission.cancel,
    )
    .unwrap();
    assert!(same_identity.is_none());
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut waiting)
            .await
            .unwrap()
            .unwrap()
            .is_none(),
        "promotion wakes reserved source admission while all background slots stay occupied"
    );
    let owner_background = app
        .explore_artwork
        .background_owners
        .acquire_many(15)
        .await
        .unwrap();
    assert!(
        work.background_slot(&app.explore_artwork.background_owners)
            .await
            .unwrap()
            .is_none()
    );
    let physical_background = app.explore_artwork.network.acquire_many(3).await.unwrap();
    let foreground = app.explore_artwork.network.try_acquire().unwrap();
    assert_eq!(app.explore_artwork.network.available_permits(), 0);
    let physical_owners = app.explore_artwork.owners.acquire_many(15).await.unwrap();
    let foreground_owner = app.explore_artwork.owners.try_acquire().unwrap();
    assert_eq!(app.explore_artwork.owners.available_permits(), 0);
    drop((
        background,
        owner_background,
        physical_background,
        foreground,
        physical_owners,
        foreground_owner,
    ));
    app.shutdown().await;
}
