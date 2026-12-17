use vcs_chunk::*;
#[test]
fn reference_vectors() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../../../vectors/v1.json")).unwrap();
    assert_eq!(v["gear"].as_array().unwrap().len(), 256);
    for (i, g) in GEAR_TABLE.iter().enumerate() {
        assert_eq!(v["gear"][i], *g)
    }
    for case in v["cases"].as_array().unwrap() {
        let n = case["size"].as_u64().unwrap() as usize;
        let mut data = vec![0; n];
        if n != 50 << 20 {
            blake3::Hasher::new()
                .update(b"v1-test-data")
                .finalize_xof()
                .fill(&mut data)
        }
        let expected: Vec<_> = case["ends"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_u64().unwrap() as usize)
            .collect();
        assert_eq!(sequential(&data), expected);
        let mut digest = blake3::Hasher::new();
        let mut start = 0;
        let actual = chunks(&data);
        assert_eq!(actual.len(), expected.len());
        for ((r, h), end) in actual.into_iter().zip(expected) {
            assert_eq!(r, start..end);
            digest.update(&h.0);
            start = end;
        }
        assert_eq!(case["digest"], digest.finalize().to_hex().as_str());
    }
}
#[test]
fn forced_cuts_out_of_phase() {
    let mut data = vec![0; (33 << 20) + 71];
    blake3::Hasher::new()
        .finalize_xof()
        .fill(&mut data[..1 << 20]);
    for n in [(16 << 20) - 1, 16 << 20, (16 << 20) + 1, data.len()] {
        let expected = sequential(&data[..n]);
        assert!(!expected.contains(&(16 << 20)) || n == 16 << 20);
        for workers in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap();
            assert_eq!(pool.install(|| parallel(&data[..n])), expected);
        }
    }
}
