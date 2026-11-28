//! The M5 gate harness: every file in `render-repros/` must render nonblank
//! and deterministic, and every layout check whose stage has been reached
//! must hold. Checks for later stages are counted as pending, never passed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use eleven_render::{render_html, Viewport, STAGE};
use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../render-repros")
}

fn checks() -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir().join("checks.json")).unwrap()).unwrap()
}

#[test]
fn every_repro_file_is_listed_in_checks_json() {
    let listed: BTreeSet<String> = checks()["repros"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["file"].as_str().unwrap().to_owned())
        .collect();
    let on_disk: BTreeSet<String> = std::fs::read_dir(dir())
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".html"))
        .collect();
    assert_eq!(listed, on_disk, "checks.json and the .html files disagree");
}

#[test]
fn repros_render_nonblank_and_deterministic() {
    let (mut pending, mut checked, mut evaluated) = (0, 0, 0);
    for r in checks()["repros"].as_array().unwrap() {
        let file = r["file"].as_str().unwrap();
        let html = std::fs::read_to_string(dir().join(file)).unwrap();
        let vp = Viewport {
            width: u32::try_from(r["viewport"][0].as_u64().unwrap()).unwrap(),
            height: u32::try_from(r["viewport"][1].as_u64().unwrap()).unwrap(),
        };
        let a = render_html(&html, vp).unwrap();
        let b = render_html(&html, vp).unwrap();
        assert!(
            r["blank"].as_bool() == Some(true) || !a.is_blank(),
            "{file} {vp:?} rendered blank"
        );
        assert_eq!(
            a.fingerprint(),
            b.fingerprint(),
            "{file} is not deterministic"
        );
        assert_eq!((a.width, a.height), (vp.width, vp.height));
        let dom = eleven_dom::parse_html(&html);
        let styles = eleven_render::compute_styles(&dom, &[]);
        let layout = eleven_render::layout_document(&dom, &styles, vp.width as f32);
        for c in r["style"].as_array().into_iter().flatten() {
            let sel = c["selector"].as_str().unwrap();
            let id = dom
                .query_selector(dom.document(), sel)
                .unwrap()
                .unwrap_or_else(|| panic!("{file}: no element matches {sel}"));
            let cs = styles.get(id).unwrap();
            for (prop, want) in c["props"].as_object().unwrap() {
                assert_eq!(
                    cs.value_of(prop).as_deref(),
                    want.as_str(),
                    "{file} {sel} {prop}"
                );
                checked += 1;
            }
        }
        for c in r["layout"].as_array().into_iter().flatten() {
            if c["stage"].as_u64().unwrap() > u64::from(STAGE) {
                pending += 1;
            } else {
                let sel = c["selector"].as_str().unwrap();
                let found = dom.query_selector(dom.document(), sel).unwrap();
                let got = found.and_then(|id| layout.get(id));
                if c["absent"].as_bool() == Some(true) {
                    assert!(got.is_none(), "{file} {sel} should have no box");
                } else {
                    let g = got.unwrap_or_else(|| panic!("{file} {sel} has no box"));
                    for (i, (name, v)) in [
                        ("x", g.x),
                        ("y", g.y),
                        ("width", g.width),
                        ("height", g.height),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let want = c["rect"][i].as_f64().unwrap() as f32;
                        assert!(
                            (v - want).abs() < 0.51,
                            "{file} {sel} {name}: got {v}, want {want}"
                        );
                    }
                }
                evaluated += 1;
            }
        }
    }
    // Visible in `--no-capture` output; not a pass.
    eprintln!(
        "style props checked: {checked}; layout checks passed: {evaluated}; pending (stage > {STAGE}): {pending}"
    );
    assert!(evaluated > 0, "no layout checks ran");
    assert!(checked > 0, "no style checks ran");
}
