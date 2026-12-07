mod fixtures;
mod load;

use std::{
    fs,
    path::{Path, PathBuf},
};

use jpegli::encoder::ChromaSubsampling;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Ladder, Timings, TransformWorker, decode};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("target/v1.0.13-phase04a-logs")
}

#[test]
fn production_artwork_release_qualification() {
    require_release().expect("qualification requires --release");
    let root = root();
    let assets = root.join("fixtures");
    let quality = root.join("quality");
    fs::create_dir_all(&quality).unwrap();
    let inputs = fixtures::fixtures(&assets);
    let provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(assets.join("manifest.json"))
            .expect("run prepare-artwork-qualification.ps1 on this host before qualification"),
    )
    .unwrap();
    let mut records = Vec::new();
    let mut comparisons = Vec::new();
    let mut failures = Vec::new();
    let dispatch = TransformWorker::default().cpu_extensions();
    for fixture in &inputs {
        fs::write(
            assets.join(format!("{}.input", fixture.name)),
            &fixture.bytes,
        )
        .unwrap();
        for ladder in [Ladder::Album, Ladder::Playlist] {
            let mut stages = Vec::new();
            let mut encoded = 0;
            for _ in 0..7 {
                let set = TransformWorker::default()
                    .transform(
                        &fixture.bytes,
                        fixture.class,
                        ladder,
                        &CancellationToken::new(),
                    )
                    .unwrap();
                encoded = set.variants.iter().map(|v| v.jpeg.len()).sum::<usize>();
                if set.timings.total_ms > 250.0 {
                    failures.push(format!(
                        "{}:{}:{:.3}ms",
                        fixture.name,
                        ladder.key(),
                        set.timings.total_ms
                    ));
                }
                stages.push(set.timings);
            }
            records.push(json!({"input":fixture.name,"class":format!("{:?}",fixture.class),"inputBytes":fixture.bytes.len(),
                "sha256":hex::encode(Sha256::digest(&fixture.bytes)),"ladder":ladder.key(),"encodedBytes":encoded,
                "stages":summary(&stages),"samples":stages}));
            write_comparisons(fixture, ladder, &quality, &mut comparisons);
        }
    }
    verify_cmyk(&assets);
    let load = load::measure(&inputs, &root);
    let service = tokio::runtime::Runtime::new().unwrap().block_on(
        crate::explore::artwork::qualification::measure(
            inputs
                .iter()
                .find(|fixture| fixture.name == "max-rgba16-oriented-p3")
                .unwrap()
                .bytes
                .clone(),
        ),
    );
    if let Some(overruns) = load["over250ms"].as_array() {
        failures.extend(
            overruns
                .iter()
                .filter_map(|value| value.as_str())
                .map(|value| format!("load:{value}")),
        );
    }
    let report = json!({"host":provenance["Host"],"fixtureProvenance":provenance,"dispatch":dispatch,
        "build":{"release":!cfg!(debug_assertions),"rustOs":std::env::consts::OS,"rustArch":std::env::consts::ARCH,
            "executable":std::env::current_exe().unwrap(),"arguments":std::env::args().collect::<Vec<_>>(),
            "runtimeRustFlags":std::env::var("RUSTFLAGS").ok(),"runtimeCargoIncremental":std::env::var("CARGO_INCREMENTAL").ok()},
        "cargoLockSha256":hex::encode(Sha256::digest(fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock")).unwrap())),
        "records":records,"qualityArtifacts":comparisons,"load":load,"serviceIntegration":service,"over250ms":failures});
    fs::write(
        root.join("qualification.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    println!("{}", serde_json::to_string(&report["over250ms"]).unwrap());
    assert!(
        failures.is_empty(),
        "complete-set qualification failed; see qualification.json"
    );
}

fn summary(samples: &[Timings]) -> serde_json::Value {
    type Metric = (&'static str, fn(&Timings) -> f64);
    let metrics: [Metric; 7] = [
        ("validate", |s| s.validate_ms),
        ("decode", |s| s.decode_ms),
        ("orientation", |s| s.orient_ms),
        ("profileFlatten", |s| s.profile_flatten_ms),
        ("resize", |s| s.resize_ms),
        ("encode", |s| s.encode_ms),
        ("total", |s| s.total_ms),
    ];
    let mut result = serde_json::Map::new();
    for (name, metric) in metrics {
        let mut values = samples.iter().map(metric).collect::<Vec<_>>();
        values.sort_by(f64::total_cmp);
        result.insert(name.into(),json!({"medianMs":values[values.len()/2],"p95Ms":values[(values.len()*95).div_ceil(100)-1],"maxMs":values[values.len()-1]}));
    }
    serde_json::Value::Object(result)
}

fn verify_cmyk(root: &Path) {
    let bytes = fs::read(root.join("cmyk-photo.jpg")).unwrap();
    let converted = decode::decode(
        &bytes,
        super::SourceClass::Hires,
        &CancellationToken::new(),
        &mut Timings::default(),
    )
    .unwrap();
    let reference = image::open(root.join("cmyk-reference.png"))
        .unwrap()
        .into_rgb8();
    assert_eq!(converted.dimensions(), reference.dimensions());
    let error = converted
        .as_raw()
        .iter()
        .zip(reference.as_raw())
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / converted.as_raw().len() as f64;
    converted.save(root.join("cmyk-production.png")).unwrap();
    println!("CMYK profile mean absolute channel error vs LittleCMS: {error:.3}");
    assert!(
        error < 5.0,
        "CMYK ICC conversion differs materially from independent reference"
    );
}

#[cfg(debug_assertions)]
fn require_release() -> Result<(), &'static str> {
    Err("debug builds are not qualified")
}
#[cfg(not(debug_assertions))]
fn require_release() -> Result<(), &'static str> {
    Ok(())
}

fn write_comparisons(
    fixture: &fixtures::Fixture,
    ladder: Ladder,
    quality: &Path,
    comparisons: &mut Vec<serde_json::Value>,
) {
    for q in [82, 85, 88] {
        for (sampling, subsampling) in [
            ("420", ChromaSubsampling::Quarter),
            ("444", ChromaSubsampling::None),
        ] {
            let set = TransformWorker::default()
                .transform_preset(
                    &fixture.bytes,
                    fixture.class,
                    ladder,
                    q as f32,
                    subsampling,
                    &CancellationToken::new(),
                )
                .unwrap();
            for variant in set.variants {
                let name = format!(
                    "{}-{}-q{q}-{sampling}-{}.jpg",
                    fixture.name,
                    ladder.key(),
                    variant.width
                );
                fs::write(quality.join(&name), &variant.jpeg).unwrap();
                comparisons.push(json!({"file":name,"width":variant.width,"height":variant.height,"bytes":variant.jpeg.len()}));
            }
        }
    }
}
