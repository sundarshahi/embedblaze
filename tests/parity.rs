//! Parity against Hugging Face (tests/fixtures/parity.json, made once by build/make_fixture.py):
//!   ids      exactly transformers' fast tokenizer's, for every case
//!   vectors  cosine >= 0.99 with sentence-transformers' fp32 e5-small, for every case (the int8 loss)
//! Needs the model files: EMBEDBLAZE_MODEL_DIR (CONTRIBUTING.md, "Set up").
use embedblaze::{model_dir, Engine, Kind};

#[derive(serde::Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}
#[derive(serde::Deserialize)]
struct Case {
    kind: String,
    text: String,
    ids: Vec<u32>,
    vector: Vec<f32>,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("fixtures/parity.json")).unwrap()
}
fn kind(k: &str) -> Kind {
    if k == "query" {
        Kind::Query
    } else {
        Kind::Passage
    }
}

#[test]
fn ids_match_hugging_face() {
    let tok = embedblaze::load_tokenizer(&model_dir()).unwrap();
    let mut bad = 0;
    for c in fixture().cases {
        let got = tok.encode(&format!("{}{}", kind(&c.kind).prefix(), c.text));
        if got != c.ids {
            bad += 1;
            eprintln!(
                "MISMATCH {:?}\n  hf:  {:?}\n  got: {:?}",
                c.text.chars().take(60).collect::<String>(),
                c.ids,
                got
            );
        }
    }
    assert_eq!(bad, 0);
}

#[test]
fn vectors_match_fp32_reference() {
    let engine = Engine::load(&model_dir(), 2).unwrap();
    let cases = fixture().cases;
    let mut worst = 1.0f32;
    let mut sum = 0.0f32;
    for k in ["query", "passage"] {
        let group: Vec<&Case> = cases.iter().filter(|c| c.kind == k).collect();
        let texts: Vec<String> = group.iter().map(|c| c.text.clone()).collect();
        let vectors = engine.embed(kind(k), &texts).unwrap();
        for (c, v) in group.iter().zip(&vectors) {
            assert_eq!(v.len(), 384);
            let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-4, "not unit length: {norm}");
            let cos: f32 = v.iter().zip(&c.vector).map(|(a, b)| a * b).sum();
            eprintln!("cos {cos:.5} {:?}", c.text.chars().take(40).collect::<String>());
            assert!(cos >= 0.99, "cosine {cos} for {:?}", c.text.chars().take(60).collect::<String>());
            worst = worst.min(cos);
            sum += cos;
        }
    }
    eprintln!("cosine vs fp32: min {worst:.5}, mean {:.5} over {} texts", sum / cases.len() as f32, cases.len());
}

/// A text gets the same vector whatever it is sent with (no batching effects, input order kept).
#[test]
fn batch_equals_one_by_one() {
    let engine = Engine::load(&model_dir(), 1).unwrap();
    let texts: Vec<String> = fixture().cases.iter().take(12).map(|c| c.text.clone()).collect();
    let together = engine.embed(Kind::Passage, &texts).unwrap();
    for (t, v) in texts.iter().zip(&together) {
        let alone = engine.embed(Kind::Passage, std::slice::from_ref(t)).unwrap();
        let cos: f32 = alone[0].iter().zip(v).map(|(a, b)| a * b).sum();
        assert!(cos > 0.9999, "{cos}");
    }
}

/// Texts the differential test (build/tokenizer_diff.py) once found ids differing on, with Hugging Face's ids.
#[test]
fn ids_match_hugging_face_on_found_cases() {
    #[derive(serde::Deserialize)]
    struct Found {
        cases: Vec<Seen>,
    }
    #[derive(serde::Deserialize)]
    struct Seen {
        text: String,
        ids: Vec<u32>,
    }
    let tok = embedblaze::load_tokenizer(&model_dir()).unwrap();
    let found: Found = serde_json::from_str(include_str!("fixtures/tokenizer_found.json")).unwrap();
    assert!(!found.cases.is_empty());
    for c in found.cases {
        assert_eq!(tok.encode(&c.text), c.ids, "{:?}", c.text.chars().take(60).collect::<String>());
    }
}
