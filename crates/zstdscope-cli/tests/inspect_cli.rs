use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

const STANDARD_MAGIC: u32 = 0xFD2F_B528;
const SKIPPABLE_MAGIC: u32 = 0x184D_2A55;
const REFERENCE_COMPRESSED_CHECKSUM: &str =
    include_str!("../../zstdscope/tests/fixtures/reference/compressed-checksum.zst.hex");

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[test]
fn inspect_prints_a_readable_standard_frame_summary() {
    let output = run_inspect(&decode_hex(REFERENCE_COMPRESSED_CHECKSUM));

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = utf8(output.stdout);
    assert!(stdout.contains("Frame #0 Standard  offset=0  size=63"));
    assert!(stdout.contains("Header  offset=4  size=3"));
    assert!(stdout.contains("window_size=10240"));
    assert!(stdout.contains("Block #0 compressed"));
    assert!(stdout.contains("declared_size=49"));
    assert!(stdout.contains("encoded_size=49"));
    assert!(stdout.contains("Content checksum  stored=0x3BC26083"));
    assert!(stdout.contains("not verified"));
}

#[test]
fn inspect_preserves_rle_declared_and_encoded_sizes_in_text_output() {
    let mut input = STANDARD_MAGIC.to_le_bytes().to_vec();
    input.extend_from_slice(&[0x00, 0x00, 0x8B, 0x00, 0x00, 0x7F]);

    let output = run_inspect(&input);

    assert!(output.status.success());
    let stdout = utf8(output.stdout);
    assert!(stdout.contains("Block #0 rle"));
    assert!(stdout.contains("declared_size=17"));
    assert!(stdout.contains("encoded_size=1"));
}

#[test]
fn inspect_prints_multiple_frames_in_input_order() {
    let standard = minimal_standard_frame();
    let skippable = skippable_frame(&[0xAA, 0xBB]);
    let input = [standard.clone(), skippable, standard].concat();

    let output = run_inspect(&input);

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = utf8(output.stdout);
    assert!(stdout.contains("Frame #0 Standard  offset=0  size=9"));
    assert!(stdout.contains("Frame #1 Skippable  offset=9  size=10"));
    assert!(stdout.contains("variant=5"));
    assert!(stdout.contains("payload_size=2"));
    assert!(stdout.contains("Frame #2 Standard  offset=19  size=9"));
}

#[test]
fn malformed_input_returns_nonzero_and_writes_only_to_stderr() {
    let output = run_inspect(&0x1234_5678_u32.to_le_bytes());

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = utf8(output.stderr);
    assert!(stderr.contains("parse error:"));
    assert!(stderr.contains("invalid top-level magic 0x12345678 at byte offset 0"));
}

#[test]
fn missing_file_returns_nonzero_and_writes_only_to_stderr() {
    let path = unique_temp_path("missing");
    let output = Command::new(binary())
        .arg("inspect")
        .arg(&path)
        .output()
        .expect("zstdscope binary must start");

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = utf8(output.stderr);
    assert!(stderr.contains("I/O error:"));
    assert!(stderr.contains(path.to_string_lossy().as_ref()));
}

#[test]
fn input_above_explicit_limit_is_rejected_with_a_clear_diagnostic() {
    let input = minimal_standard_frame();
    let output = run_inspect_with_limit(&input, (input.len() - 1) as u64);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = utf8(output.stderr);
    assert!(stderr.contains("input too large:"));
    assert!(stderr.contains("9 bytes"));
    assert!(stderr.contains("8 bytes"));
    assert!(stderr.contains("--max-input-bytes"));
}

#[test]
fn input_equal_to_explicit_limit_is_accepted() {
    let input = minimal_standard_frame();
    let output = run_inspect_with_limit(&input, input.len() as u64);

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
}

#[test]
fn input_limit_is_checked_before_parsing() {
    let malformed = vec![0xFF; 9];
    let output = run_inspect_with_limit(&malformed, 8);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = utf8(output.stderr);
    assert!(stderr.contains("input too large:"));
    assert!(!stderr.contains("parse error:"));
}

#[test]
fn inspect_help_documents_the_default_input_limit() {
    let output = Command::new(binary())
        .arg("inspect")
        .arg("--help")
        .output()
        .expect("zstdscope binary must start");

    assert!(output.status.success());
    let stdout = utf8(output.stdout);
    assert!(stdout.contains("--max-input-bytes"));
    assert!(stdout.contains("268435456"));
}

// Hand-built structural-envelope fixtures with empty Raw blocks; these tests
// exercise inspection counts, not decompression or checksum validity.
fn standard_frame_with_blocks(count: usize) -> Vec<u8> {
    assert!(count > 0);
    let mut frame = STANDARD_MAGIC.to_le_bytes().to_vec();
    frame.extend_from_slice(&[0, 0]);
    for _ in 1..count {
        frame.extend_from_slice(&[0, 0, 0]);
    }
    frame.extend_from_slice(&[1, 0, 0]);
    frame
}

fn run_with_options(input: &[u8], options: &[&str]) -> Output {
    let file = TempInput::new(input);
    Command::new(binary())
        .arg("inspect")
        .arg(&file.path)
        .args(options)
        .output()
        .expect("zstdscope binary must start")
}

fn assert_limit_error(output: Output, resource: &str, offset: usize, limit: usize, flag: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = utf8(output.stderr);
    assert!(stderr.contains(resource), "{stderr}");
    assert!(
        stderr.contains(&format!("byte offset {offset}")),
        "{stderr}"
    );
    assert!(stderr.contains(&format!("limit is {limit}")), "{stderr}");
    assert!(stderr.contains(flag), "{stderr}");
}

#[test]
fn frame_limit_counts_standard_and_skippable_frames() {
    let input = [minimal_standard_frame(), skippable_frame(&[])].concat();
    let at_limit = run_with_options(&input, &["--max-frames", "2", "--json"]);
    assert!(at_limit.status.success());
    assert!(at_limit.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&at_limit.stdout).unwrap()["frames"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for mode in [vec![], vec!["--json"]] {
        let mut args = vec!["--max-frames", "1"];
        args.extend(mode);
        assert_limit_error(
            run_with_options(&input, &args),
            "Frames",
            9,
            1,
            "--max-frames",
        );
    }
}

#[test]
fn per_frame_limit_resets_at_the_next_frame() {
    let frame = standard_frame_with_blocks(2);
    let input = [frame.clone(), frame].concat();
    assert!(
        run_with_options(&input, &["--max-blocks-per-frame", "2"])
            .status
            .success()
    );
    assert_limit_error(
        run_with_options(&input, &["--max-blocks-per-frame", "1", "--json"]),
        "BlocksPerFrame",
        9,
        1,
        "--max-blocks-per-frame",
    );
}

#[test]
fn total_block_limit_is_shared_across_frames() {
    let frame = standard_frame_with_blocks(2);
    let input = [frame.clone(), skippable_frame(&[]), frame].concat();
    assert!(
        run_with_options(&input, &["--max-total-blocks", "4"])
            .status
            .success()
    );
    assert_limit_error(
        run_with_options(&input, &["--max-total-blocks", "3", "--json"]),
        "TotalBlocks",
        29,
        3,
        "--max-total-blocks",
    );
}

#[test]
fn each_default_metadata_limit_is_enforced() {
    let frames = skippable_frame(&[]).repeat(16_385);
    assert_limit_error(
        run_with_options(&frames, &[]),
        "Frames",
        16_384 * 8,
        16_384,
        "--max-frames",
    );
    let blocks = standard_frame_with_blocks(65_537);
    assert_limit_error(
        run_with_options(&blocks, &[]),
        "BlocksPerFrame",
        6 + 65_536 * 3,
        65_536,
        "--max-blocks-per-frame",
    );
    let full_frame = standard_frame_with_blocks(65_536);
    let mut total = full_frame.repeat(4);
    total.extend_from_slice(&minimal_standard_frame());
    assert_limit_error(
        run_with_options(&total, &[]),
        "TotalBlocks",
        full_frame.len() * 4 + 6,
        262_144,
        "--max-total-blocks",
    );
}

#[test]
fn overriding_one_limit_does_not_disable_the_others() {
    let blocks = standard_frame_with_blocks(65_537);
    assert_limit_error(
        run_with_options(&blocks, &["--max-frames", "100000"]),
        "BlocksPerFrame",
        6 + 65_536 * 3,
        65_536,
        "--max-blocks-per-frame",
    );
    let input = [minimal_standard_frame(), minimal_standard_frame()].concat();
    assert_limit_error(
        run_with_options(&input, &["--max-total-blocks", "500", "--max-frames", "1"]),
        "Frames",
        9,
        1,
        "--max-frames",
    );
    let accepted = run_with_options(
        &input,
        &[
            "--max-frames",
            "2",
            "--max-blocks-per-frame",
            "1",
            "--max-total-blocks",
            "2",
            "--json",
        ],
    );
    assert!(accepted.status.success());
    assert!(accepted.stderr.is_empty());
    let default = run_with_options(&input, &["--json"]);
    assert_eq!(accepted.stdout, default.stdout);
}

#[test]
fn metadata_limit_options_reject_invalid_counts() {
    for flag in [
        "--max-frames",
        "--max-blocks-per-frame",
        "--max-total-blocks",
    ] {
        for value in [
            "0",
            "-1",
            "not-a-number",
            "9999999999999999999999999999999999999",
        ] {
            let arg = format!("{flag}={value}");
            let output = run_with_options(&minimal_standard_frame(), &[&arg]);
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let stderr = utf8(output.stderr);
            assert!(stderr.contains(flag), "{stderr}");
            assert!(stderr.contains("invalid value"), "{stderr}");
        }
    }
}

#[test]
fn inspect_help_documents_the_default_metadata_limits() {
    let output = Command::new(binary())
        .args(["inspect", "--help"])
        .output()
        .expect("zstdscope binary must start");
    assert!(output.status.success());
    let stdout = utf8(output.stdout);
    for (flag, limit) in [
        ("--max-frames", "16384"),
        ("--max-blocks-per-frame", "65536"),
        ("--max-total-blocks", "262144"),
    ] {
        assert!(stdout.contains(flag));
        assert!(stdout.contains(limit));
    }
}

fn run_inspect(input: &[u8]) -> Output {
    let file = TempInput::new(input);
    Command::new(binary())
        .arg("inspect")
        .arg(&file.path)
        .output()
        .expect("zstdscope binary must start")
}

fn run_inspect_with_limit(input: &[u8], max_input_bytes: u64) -> Output {
    let file = TempInput::new(input);
    Command::new(binary())
        .arg("inspect")
        .arg(&file.path)
        .arg("--max-input-bytes")
        .arg(max_input_bytes.to_string())
        .output()
        .expect("zstdscope binary must start")
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_zstdscope")
}

fn minimal_standard_frame() -> Vec<u8> {
    let mut frame = STANDARD_MAGIC.to_le_bytes().to_vec();
    frame.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00]);
    frame
}

fn skippable_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = SKIPPABLE_MAGIC.to_le_bytes().to_vec();
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn decode_hex(source: &str) -> Vec<u8> {
    let compact: String = source.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert_eq!(compact.len() % 2, 0);
    (0..compact.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&compact[index..index + 2], 16).unwrap())
        .collect()
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("CLI output must be UTF-8")
}

fn unique_temp_path(label: &str) -> PathBuf {
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "zstdscope-cli-{label}-{}-{sequence}.zst",
        std::process::id()
    ))
}

struct TempInput {
    path: PathBuf,
}

impl TempInput {
    fn new(bytes: &[u8]) -> Self {
        let path = unique_temp_path("input");
        fs::write(&path, bytes).expect("temporary fixture must be writable");
        Self { path }
    }
}

impl Drop for TempInput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
