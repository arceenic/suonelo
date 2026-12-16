use super::*;
use serde_json::json;

#[test]
fn builds_exact_endpoints_and_genre_params_for_all_categories() {
    let cases = [
        (
            ExploreCategory::NewReleases,
            "album/getFeatured",
            "new-releases-full",
            "genre_id",
        ),
        (
            ExploreCategory::Playlists,
            "playlist/getFeatured",
            "editor-picks",
            "genre_ids",
        ),
        (
            ExploreCategory::Essentials,
            "album/getFeatured",
            "ideal-discography",
            "genre_id",
        ),
        (
            ExploreCategory::TopAlbums,
            "album/getFeatured",
            "best-sellers",
            "genre_id",
        ),
        (
            ExploreCategory::Awards,
            "album/getFeatured",
            "press-awards",
            "genre_id",
        ),
    ];
    for (cat, expected_ep, expected_type, expected_genre_key) in cases {
        let (ep, params) = build_explore_params(cat, &[], 24, 0);
        assert_eq!(ep, expected_ep);
        assert!(params.contains(&("type", expected_type.to_owned())));
        assert!(!params.iter().any(|(k, _)| *k == expected_genre_key));

        let (ep2, params2) = build_explore_params(cat, &[80, 112], 24, 24);
        assert_eq!(ep2, expected_ep);
        assert!(params2.contains(&(expected_genre_key, "80,112".to_owned())));
        assert!(params2.contains(&("offset", "24".to_owned())));
    }
}

#[test]
fn parses_albums_playlists_strips_html_and_validates_artwork_urls() {
    let album_resp = json!({
        "albums": {
            "total": 1,
            "items": [{
                "id": "abc123", "title": "Blue Train...", "version": "Remastered",
                "artist": {"id": 10, "name": "John Coltrane"}, "genre": {"id": 80, "name": "Jazz"},
                "awards": [{"name": "Qobuzissime"}], "tracks_count": 5, "duration": 2520,
                "maximum_bit_depth": 24, "maximum_sampling_rate": 192.0, "hires": true,
                "parental_warning": false, "streamable": true, "release_date_original": "1957-09-15",
                "description": "<p>Classic <b>hard bop</b>&nbsp;session.<script>alert(1)</script></p>",
                "image": {"large": "https://static.qobuz.com/images/covers/abc.jpg?user_auth_token=secret&size=600"}
            }]
        }
    });
    let page = parse_featured_page(&album_resp, ExploreCategory::Awards).unwrap();
    let a = &page.items[0];
    assert_eq!(a.kind, ExploreItemKind::Album);
    assert_eq!(a.title, "Blue Train…");
    assert_eq!(a.award.as_deref(), Some("Qobuzissime"));
    assert_eq!(a.edition.as_deref(), Some("(Remastered)"));
    assert_eq!(a.description.as_deref(), Some("Classic hard bop session."));
    assert_eq!(
        a.artwork.as_deref(),
        Some("https://static.qobuz.com/images/covers/abc.jpg?size=600")
    );

    let playlist_resp = json!({
        "playlists": {
            "total": 2,
            "items": [
                {
                    "id": 98765, "name": "Late Night Jazz", "owner": {"name": "Qobuz Editorial"},
                    "genres": [{"id": 80, "name": "Jazz"}], "tracks_count": 30, "duration": 7200,
                    "description": "<div>Smooth <i>evening</i> picks &amp; ballads.</div>",
                    "image_rectangle": ["https://static.qobuz.com/img/rect-hires.jpg?token=leak"],
                    "image_rectangle_mini": ["https://static.qobuz.com/img/rect-mini.jpg?token=leak"]
                },
                {
                    "id": 98766, "name": "Evil Art",
                    "images300": ["http://static.qobuz.com/insecure.jpg"],
                    "images150": ["https://evil.example.com/phish.jpg"]
                }
            ]
        }
    });
    let pl_page = parse_featured_page(&playlist_resp, ExploreCategory::Playlists).unwrap();
    assert_eq!(pl_page.items[0].kind, ExploreItemKind::Playlist);
    assert_eq!(pl_page.items[0].genre.as_deref(), Some("Jazz"));
    assert_eq!(
        pl_page.items[0].description.as_deref(),
        Some("Smooth evening picks & ballads.")
    );
    assert_eq!(
        pl_page.items[0].artwork.as_deref(),
        Some("https://static.qobuz.com/img/rect-hires.jpg")
    );
    assert_eq!(
        pl_page.items[0].detail_artwork.as_deref(),
        Some("https://static.qobuz.com/img/rect-hires.jpg")
    );
    let mini_only = json!({
        "id": 98767, "name": "Fallback Playlist",
        "image_rectangle_mini": ["https://static.qobuz.com/img/rect-mini.jpg?token=leak"]
    });
    let mini_item = parse_playlist_item(&mini_only).unwrap();
    assert_eq!(
        mini_item.artwork.as_deref(),
        Some("https://static.qobuz.com/img/rect-mini.jpg")
    );
    assert_eq!(mini_item.detail_artwork, mini_item.artwork);
    assert!(pl_page.items[1].artwork.is_none());
    assert!(validate_qobuz_artwork_url("https://user:pass@static.qobuz.com/a.jpg").is_none());
    assert!(validate_qobuz_artwork_url("https://notqobuz.com/a.jpg").is_none());
    assert!(validate_qobuz_artwork_url("http://static.qobuz.com/a.jpg").is_none());

    let compilation_resp = json!({
        "id": "nowxmas01", "title": "NOW That's What I Call Christmas",
        "artist": {"id": 145383, "name": "Various Artists"},
        "tracks_count": 2, "displayable": true, "streamable": true,
        "tracks": {
            "total": 2,
            "items": [
                {"id": 1001, "title": "Last Christmas", "track_number": 1, "displayable": false, "streamable": true},
                {"id": 1002, "title": "White Christmas", "track_number": 2, "displayable": false, "streamable": false}
            ]
        }
    });
    let (comp_item, comp_tracks, comp_total, comp_raw) =
        parse_album_detail(&compilation_resp).unwrap();
    assert_eq!(comp_item.title, "NOW That's What I Call Christmas");
    assert_eq!(comp_total, Some(2));
    assert_eq!(comp_raw, 2);
    assert_eq!(comp_tracks.len(), 2);
    assert_eq!(comp_tracks[0].title, "Last Christmas");
    assert_eq!(comp_tracks[1].streamable, Some(false));
}

#[test]
fn single_pass_strip_html_handles_scripts_entities_unclosed_tags_ellipsis_and_limits() {
    assert_eq!(
        strip_html("<p>Hello&nbsp;<b>World</b>...</p><style>.x{}</style><p>Next &lt;tag&gt; &amp; &#39;quote&#39; &apos;s&apos; &quot;ok&quot;</p>").as_deref(),
        Some("Hello World… Next <tag> & 'quote' 's' \"ok\"")
    );
    assert_eq!(
        strip_html("<script>ignore</SCRIPT>Kept"),
        Some("Kept".into())
    );
    assert_eq!(strip_html("<p>&nbsp; \n\t </p>"), None);
    assert_eq!(strip_html("Before<unclosed"), Some("Before".into()));
    assert_eq!(strip_html(&"a".repeat(2500)).unwrap().len(), 2000);
}
