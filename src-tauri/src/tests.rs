//! Regression tests for the A-B section save.
//!
//! Every case here was a real data-loss path. Saving a cut over its own source used to
//! delete the original and produce no cut at all; a destination whose path string merely
//! differed in case let ffmpeg truncate the source while it was still reading it, and
//! report success. The rule these encode: `save_section` may never destroy a file that
//! existed before it ran.
//!
//! The ffmpeg-backed tests no-op when ffmpeg is not on PATH.

use super::*;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vp-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create test dir");
    dir
}

/// A real H.264/AAC clip, so the stream-copy path behaves the way it does live.
fn make_clip(path: &Path, seconds: u32) {
    let status = Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size=320x240:rate=30:duration={seconds}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={seconds}"),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            "-y",
        ])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "failed to build the test clip");
    assert!(path.exists(), "test clip missing");
}

fn duration_of(path: &Path) -> f64 {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe failed on {}", path.display());
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0.0)
}

/// Decodes every frame and fails on any error output. This is what separates a real cut
/// from the truncated stub the source-clobbering bug used to leave behind — that stub
/// still probes as a video, it just falls apart when read.
fn assert_decodes_cleanly(path: &Path) {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .expect("run ffmpeg");
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{} failed to decode", path.display());
    assert!(errors.trim().is_empty(), "{} decoded with errors: {errors}", path.display());
}

/// A stand-in Recycle Bin: `dir/bin/<name>`. Tests never touch the real one — the real
/// `recycle_file` is exercised by the ignored `real_recycle_bin_round_trip`.
fn bin_in(dir: &Path) -> impl Fn(&Path) -> Result<(), String> {
    let bin = dir.join("bin");
    move |path: &Path| {
        fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
        fs::rename(path, bin.join(path.file_name().unwrap())).map_err(|e| e.to_string())
    }
}

/// For saves that must never need to recycle anything: calling it fails the test.
fn no_recycle(path: &Path) -> Result<(), String> {
    panic!("nothing should have been recycled, but {} was", path.display());
}

/// A Recycle Bin that refuses, like a share with none or a file still held open.
fn refusing_recycle(_path: &Path) -> Result<(), String> {
    Err("no Recycle Bin here".to_string())
}

fn assert_no_scratch_left(dir: &Path) {
    let leftovers: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".vp-save-"))
        .collect();
    assert!(leftovers.is_empty(), "scratch files left behind: {leftovers:?}");
}

/// Trim the first 3s and keep the same filename: the case that used to delete the
/// original and leave the user with neither the cut nor the source.
#[test]
fn overwriting_the_source_in_place_produces_the_cut() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("inplace");
    let clip = dir.join("Clip.mp4");
    make_clip(&clip, 10);

    let path = clip.to_string_lossy().to_string();
    let note = save_section_blocking(path.clone(), 3.0, 10.0, path, false, None, &bin_in(&dir))
        .expect("save should succeed");

    assert!(clip.exists(), "the original was deleted");
    let duration = duration_of(&clip);
    assert!((duration - 7.0).abs() < 0.5, "expected a ~7s cut, got {duration}s");
    assert_decodes_cleanly(&clip);
    assert_no_scratch_left(&dir);

    // The full original went to the Recycle Bin under its own name, intact.
    let recycled = dir.join("bin").join("Clip.mp4");
    assert!(recycled.exists(), "the original did not reach the Recycle Bin");
    let original = duration_of(&recycled);
    assert!((original - 10.0).abs() < 0.5, "the recycled original is {original}s, not 10s");
    assert_decodes_cleanly(&recycled);
    assert!(note.contains("Recycle Bin"), "the user is not told where the original went: {note:?}");
}

/// When the existing file can't be recycled, it is not replaced either: it stays exactly
/// as it was, and the finished cut is kept beside it under a free name.
#[test]
fn an_unrecyclable_destination_is_left_alone_and_the_cut_is_parked() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("norecycle");
    let clip = dir.join("Clip.mp4");
    make_clip(&clip, 10);
    let before = fs::read(&clip).expect("read clip");

    let path = clip.to_string_lossy().to_string();
    let error = save_section_blocking(path.clone(), 3.0, 10.0, path, false, None, &refusing_recycle)
        .expect_err("a refused recycle must fail the save");

    assert_eq!(before, fs::read(&clip).unwrap(), "the original was modified");
    let parked = dir.join("Clip (1).mp4");
    assert!(parked.exists(), "the cut was thrown away: {error}");
    assert!((duration_of(&parked) - 7.0).abs() < 0.5);
    assert!(error.contains("Clip (1).mp4"), "the error doesn't say where the cut is: {error}");
    assert_no_scratch_left(&dir);
}

/// A save to a fresh name has nothing to recycle and nothing to report.
#[test]
fn saving_to_a_new_name_recycles_nothing() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("newname");
    let clip = dir.join("Clip.mp4");
    make_clip(&clip, 6);
    let before = fs::read(&clip).expect("read clip");
    let out = dir.join("Clip_cut.mp4");

    let note = save_section_blocking(
        clip.to_string_lossy().to_string(),
        1.0,
        4.0,
        out.to_string_lossy().to_string(),
        false,
        None,
        &no_recycle,
    )
    .expect("save should succeed");

    assert_eq!(note, "");
    assert_eq!(before, fs::read(&clip).unwrap(), "the source was modified");
    assert!((duration_of(&out) - 3.0).abs() < 0.5);
    assert_no_scratch_left(&dir);
}

/// The gate in front of the swap: ffmpeg exiting 0 is not enough to replace a file.
#[test]
fn a_cut_that_is_empty_unreadable_or_short_is_refused() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("verify");
    let empty = dir.join("empty.mp4");
    fs::write(&empty, b"").unwrap();
    let junk = dir.join("junk.mp4");
    fs::write(&junk, b"this is not a video").unwrap();
    let clip = dir.join("four.mp4");
    make_clip(&clip, 4);

    assert!(verify_cut(&empty, 4.0, true).is_err(), "an empty cut passed");
    assert!(verify_cut(&junk, 4.0, true).is_err(), "an unreadable cut passed");
    assert!(verify_cut(&clip, 9.0, true).is_err(), "a 4s cut passed for a 9s section");
    assert!(verify_cut(&clip, 4.0, true).is_ok(), "a correct cut was refused");
    // A stream copy can start a little before A, so longer is fine.
    assert!(verify_cut(&clip, 3.0, true).is_ok(), "a slightly long cut was refused");
}

/// The real Recycle Bin, once, by hand: `cargo test -- --ignored real_recycle_bin`.
/// Recycles a uniquely named scratch file, finds it in the bin, then purges just that item.
#[test]
#[ignore]
fn real_recycle_bin_round_trip() {
    let dir = test_dir("realbin");
    let name = format!("vp-recycle-probe-{}.txt", std::process::id());
    let file = dir.join(&name);
    fs::write(&file, b"probe").unwrap();

    recycle_file(&file).expect("recycle should succeed on a local drive");
    assert!(!file.exists(), "the file is still in place");

    let items: Vec<_> = trash::os_limited::list()
        .expect("list the Recycle Bin")
        .into_iter()
        .filter(|item| item.name == name.as_str())
        .collect();
    assert_eq!(items.len(), 1, "the file is not in the Recycle Bin");
    assert_eq!(
        fs::canonicalize(&items[0].original_parent).unwrap(),
        fs::canonicalize(&dir).unwrap(),
        "Restore would not put it back where it was"
    );
    trash::os_limited::purge_all(items).expect("purge the probe");
}

/// One file, two path strings. ffmpeg's own in-place guard is a plain string compare, so
/// this slipped past it and truncated the source mid-read while exiting 0.
#[test]
fn case_differing_destination_does_not_truncate_the_source() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("case");
    let clip = dir.join("Clip.mp4");
    make_clip(&clip, 10);

    let source = clip.to_string_lossy().to_string();
    let destination = dir.join("clip.mp4").to_string_lossy().to_string();
    assert_ne!(source, destination, "the test needs two different strings");
    assert!(
        is_same_file(Path::new(&source), Path::new(&destination)),
        "these must resolve to one file for this test to mean anything"
    );

    save_section_blocking(source, 3.0, 10.0, destination, false, None, &bin_in(&dir))
        .expect("save should succeed");

    let duration = duration_of(&clip);
    assert!(
        (duration - 7.0).abs() < 0.5,
        "expected a complete ~7s cut, got {duration}s — a short stub means the source was \
         clobbered while ffmpeg was reading it"
    );
    assert_decodes_cleanly(&clip);
    assert_no_scratch_left(&dir);
}

/// A failed encode must not touch a destination that already held something.
#[test]
fn a_failed_save_leaves_an_existing_destination_alone() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("failure");
    let broken = dir.join("broken.mp4");
    fs::write(&broken, b"this is not a video").expect("write junk source");
    let destination = dir.join("keep-me.mp4");
    make_clip(&destination, 4);
    let before = fs::read(&destination).expect("read destination");

    let result = save_section_blocking(
        broken.to_string_lossy().to_string(),
        0.0,
        2.0,
        destination.to_string_lossy().to_string(),
        false,
        None,
        &no_recycle,
    );

    assert!(result.is_err(), "a junk source should fail");
    assert!(destination.exists(), "the pre-existing destination was deleted");
    assert_eq!(before, fs::read(&destination).unwrap(), "the destination was modified");
    assert_no_scratch_left(&dir);
}

#[test]
fn a_missing_source_is_rejected_before_ffmpeg_runs() {
    let dir = test_dir("missing");
    let destination = dir.join("out.mp4");
    let result = save_section_blocking(
        dir.join("nope.mp4").to_string_lossy().to_string(),
        0.0,
        2.0,
        destination.to_string_lossy().to_string(),
        false,
        None,
        &no_recycle,
    );
    assert!(result.is_err());
    assert!(!destination.exists(), "nothing should have been created");
}

#[test]
fn an_empty_or_inverted_section_is_rejected() {
    let dir = test_dir("range");
    let clip = dir.join("Clip.mp4");
    fs::write(&clip, b"placeholder").expect("write placeholder");
    let out = dir.join("out.mp4").to_string_lossy().to_string();
    let src = clip.to_string_lossy().to_string();
    assert!(save_section_blocking(src.clone(), 5.0, 5.0, out.clone(), false, None, &no_recycle).is_err());
    assert!(save_section_blocking(src, 8.0, 2.0, out, false, None, &no_recycle).is_err());
}

#[test]
fn same_file_check_sees_through_separators_and_case() {
    let dir = test_dir("samefile");
    let clip = dir.join("Clip.mp4");
    fs::write(&clip, b"x").expect("write clip");
    let other = dir.join("Other.mp4");
    fs::write(&other, b"x").expect("write other");

    let exact = clip.to_string_lossy().to_string();
    assert!(is_same_file(Path::new(&exact), Path::new(&exact)));
    assert!(is_same_file(Path::new(&exact), Path::new(&exact.to_lowercase())));
    assert!(is_same_file(Path::new(&exact), Path::new(&exact.replace('\\', "/"))));
    assert!(!is_same_file(&clip, &other));
    assert!(!is_same_file(&clip, &dir.join("does-not-exist.mp4")));
}

#[test]
fn scratch_path_sits_beside_the_target_and_keeps_its_extension() {
    let target = Path::new("D:\\videos\\Clip.mkv");
    let scratch = scratch_path_for(target);
    assert_eq!(scratch.parent(), target.parent());
    assert_eq!(scratch.extension().unwrap(), "mkv");
    assert_ne!(scratch, target.to_path_buf());
    assert_eq!(scratch_path_for(Path::new("out")).extension().unwrap(), "mp4");
}

// ---------------------------------------------------------------------------------
// Corrupt-file parsing.
//
// A corrupt MP4 whose box header declares a 64-bit extended size of u64::MAX made
// `offset + size` overflow. Under the debug profile's overflow checks that is a panic,
// and it happened on the main thread inside a function that cannot unwind, so the whole
// process aborted with STATUS_STACK_BUFFER_OVERRUN: opening one bad file killed the
// player outright, with no error message and no window left. The rule these encode:
// `get_codec_info` may return None, but it may never panic.
// ---------------------------------------------------------------------------------

fn write_bytes(path: &Path, parts: &[&[u8]]) {
    let mut data = Vec::new();
    for part in parts {
        data.extend_from_slice(part);
    }
    fs::write(path, data).expect("write test file");
}

/// An `ftyp` box, so the file passes the container sniff and reaches the box walker.
fn ftyp() -> Vec<u8> {
    let payload = b"isom\x00\x00\x02\x00isomiso2avc1mp41";
    let mut out = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(payload);
    out
}

/// A box header declaring size==1 (64-bit extended) with an extended size of u64::MAX.
fn huge_64bit_box(box_type: &[u8; 4]) -> Vec<u8> {
    let mut out = 1u32.to_be_bytes().to_vec();
    out.extend_from_slice(box_type);
    out.extend_from_slice(&u64::MAX.to_be_bytes());
    out
}

#[test]
fn a_huge_top_level_box_size_does_not_overflow_the_scan() {
    let dir = test_dir("badouterbox");
    let path = dir.join("bad.mp4");
    write_bytes(&path, &[&ftyp(), &huge_64bit_box(b"mdat"), &[0u8; 64]]);
    assert_eq!(mp4_codec_info(&path), None);
}

#[test]
fn a_huge_nested_box_size_does_not_overflow_the_walk() {
    let dir = test_dir("badinnerbox");
    let path = dir.join("bad.mp4");
    // moov > trak > mdia > minf > stbl, where stbl claims a 64-bit size of u64::MAX.
    let mut inner = huge_64bit_box(b"stbl");
    for name in [b"minf", b"mdia", b"trak", b"moov"] {
        let mut wrapped = ((8 + inner.len()) as u32).to_be_bytes().to_vec();
        wrapped.extend_from_slice(name);
        wrapped.extend_from_slice(&inner);
        inner = wrapped;
    }
    write_bytes(&path, &[&ftyp(), &inner]);
    assert_eq!(mp4_codec_info(&path), None);
}

#[test]
fn truncated_and_garbage_files_are_rejected_without_panicking() {
    let dir = test_dir("junk");
    let garbage = dir.join("garbage.mp4");
    fs::write(&garbage, (0..4096u32).map(|n| (n % 251) as u8).collect::<Vec<_>>())
        .expect("write garbage");
    assert_eq!(mp4_codec_info(&garbage), None);

    // A valid header whose moov box claims far more bytes than the file holds.
    let short = dir.join("short.mp4");
    let mut moov = 8_000_000u32.to_be_bytes().to_vec();
    moov.extend_from_slice(b"moov");
    write_bytes(&short, &[&ftyp(), &moov, &[0u8; 32]]);
    assert_eq!(mp4_codec_info(&short), None);

    let empty = dir.join("empty.mp4");
    fs::write(&empty, b"").expect("write empty");
    assert_eq!(mp4_codec_info(&empty), None);
}

#[test]
fn a_real_clip_still_reports_its_codecs() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("codecs");
    let clip = dir.join("Clip.mp4");
    make_clip(&clip, 2);
    let codecs = mp4_codec_info(&clip).expect("a real clip should parse");
    assert!(codecs.iter().any(|c| c == "H.264"), "expected H.264, got {codecs:?}");
    assert!(codecs.iter().any(|c| c == "AAC"), "expected AAC, got {codecs:?}");
}

// ---------------------------------------------------------------------------------
// Sidecar subtitles
// ---------------------------------------------------------------------------------

#[test]
fn srt_becomes_vtt_with_dotted_timestamps() {
    let srt = "1\r\n00:00:01,500 --> 00:00:03,000\r\nHello\r\n";
    let vtt = srt_to_vtt(srt);
    assert!(vtt.starts_with("WEBVTT\n"), "missing WEBVTT header: {vtt:?}");
    assert!(vtt.contains("00:00:01.500 --> 00:00:03.000"), "timings not converted: {vtt:?}");
    assert!(vtt.contains("Hello"));
    // Commas in the dialogue itself must survive — only cue timing lines are rewritten.
    assert!(srt_to_vtt("1\n00:00:01,000 --> 00:00:02,000\nWait, no\n").contains("Wait, no"));
}

#[test]
fn sidecars_match_the_video_stem_and_nothing_else() {
    let dir = test_dir("subs");
    let video = dir.join("Clip.mp4");
    fs::write(&video, b"x").expect("write video");
    fs::write(dir.join("Clip.srt"), "1\n00:00:01,000 --> 00:00:02,000\nplain\n").unwrap();
    fs::write(dir.join("Clip.en.vtt"), "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nenglish\n").unwrap();
    fs::write(dir.join("Other.srt"), "1\n00:00:01,000 --> 00:00:02,000\nnope\n").unwrap();
    fs::write(dir.join("Clip.txt"), "not a subtitle").unwrap();

    let tracks = find_sidecar_subtitles(&video);
    let labels: Vec<&str> = tracks.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, vec!["Subtitles", "en"], "got {labels:?}");
    assert!(tracks.iter().all(|t| t.vtt.starts_with("WEBVTT")));
    assert!(!tracks.iter().any(|t| t.vtt.contains("nope")), "picked up another video's subs");
}

#[test]
fn no_sidecars_is_an_empty_list_not_an_error() {
    let dir = test_dir("nosubs");
    let video = dir.join("Clip.mp4");
    fs::write(&video, b"x").expect("write video");
    assert!(find_sidecar_subtitles(&video).is_empty());
    assert!(find_sidecar_subtitles(&dir.join("does-not-exist.mp4")).is_empty());
}

#[test]
fn parked_fallback_name_does_not_collide() {
    let dir = test_dir("parked");
    let target = dir.join("Clip.mp4");
    fs::write(&target, b"x").expect("write target");
    let first = unique_sibling(&target);
    assert_eq!(first, dir.join("Clip (1).mp4"));
    fs::write(&first, b"x").expect("write first");
    assert_eq!(unique_sibling(&target), dir.join("Clip (2).mp4"));
}

// ---- Frame table (precision seek) ----

fn probe_lines(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().map(str::to_string)
}

#[test]
fn frame_probe_sorts_b_frame_decode_order_and_marks_keyframes() {
    // Decode order of an IPBB stream: presentation order is 0, 3, 1, 2 frames.
    let out = "stream|r_frame_rate=30/1|avg_frame_rate=30/1\n\
               packet|pts_time=0.000000|flags=K__\n\
               packet|pts_time=0.100000|flags=___\n\
               packet|pts_time=0.033333|flags=___\n\
               packet|pts_time=0.066667|flags=___\n";
    let table = parse_frame_probe(probe_lines(out));
    assert_eq!(table.pts, vec![0.0, 0.033333, 0.066667, 0.1]);
    assert_eq!(table.keyframes, vec![0]);
    assert_eq!(table.nominal_fps, Some(30.0));
}

#[test]
fn frame_probe_skips_edit_list_discards_and_missing_pts() {
    let out = "packet|pts_time=-0.066667|flags=K_D\n\
               packet|pts_time=N/A|flags=___\n\
               packet|pts_time=0.000000|flags=K__\n\
               packet|pts_time=0.040000|flags=___\n\
               packet|pts_time=0.040000|flags=___\n\
               stream|r_frame_rate=0/0|avg_frame_rate=25/1\n";
    let table = parse_frame_probe(probe_lines(out));
    assert_eq!(table.pts, vec![0.0, 0.04], "discarded, N/A and duplicate pts dropped");
    assert_eq!(table.keyframes, vec![0]);
    assert_eq!(table.nominal_fps, None, "0/0 is not a rate");
    assert_eq!(table.avg_fps, Some(25.0));
}

#[test]
fn frame_rate_parsing_rejects_nonsense() {
    assert_eq!(parse_rate("30000/1001").map(|r| (r * 1000.0).round()), Some(29970.0));
    assert_eq!(parse_rate("90000/1"), None);
    assert_eq!(parse_rate("1/0"), None);
    assert_eq!(parse_rate("garbage"), None);
}

#[test]
fn open_dialog_starts_in_newest_recordings_month_by_name() {
    let root = test_dir("recordings-months");
    for name in ["Recordings 06-2026", "Recordings 12-2025", "Recordings 11-2026", "NSFW", "Recordings 13-2026"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    fs::write(root.join("Recordings 12-2026"), b"a file, not a folder").unwrap();
    // Touch an old month last, so mtime would pick the wrong one.
    fs::write(root.join("Recordings 06-2026").join("moved.mp4"), b"x").unwrap();
    assert_eq!(newest_month_folder(&root), Some(root.join("Recordings 11-2026")));

    let empty = test_dir("recordings-none");
    fs::create_dir_all(empty.join("Quest")).unwrap();
    assert_eq!(newest_month_folder(&empty), None);
    assert_eq!(newest_month_folder(&empty.join("missing")), None);
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&empty);
}

// ==============================
// Popped-out frames
// ==============================

mod popped_frames {
    use super::super::frames::{
        place_frame, resized_under, screen_of, size_among, Claim, FrameBook, FrameKey, FramePicture,
        Rect, Screen, MAX_FRAMES,
    };

    const WORK: Rect = Rect { x: 0.0, y: 0.0, w: 2560.0, h: 1400.0 };
    const SECOND: Rect = Rect { x: 2560.0, y: 0.0, w: 1920.0, h: 1040.0 };
    const HOME: Screen = Screen { work: WORK, scale: 1.0 };
    const PLAYER: Rect = Rect { x: 100.0, y: 100.0, w: 1280.0, h: 817.0 };
    const HD: (f64, f64) = (1920.0, 1080.0);

    fn key(path: &str, time_us: i64) -> FrameKey {
        FrameKey { path: path.into(), modified: None, time_us }
    }

    fn inside(work: &Rect, rect: &Rect) -> bool {
        rect.x >= work.x
            && rect.y >= work.y
            && rect.right() <= work.right()
            && rect.bottom() <= work.bottom()
    }

    #[test]
    fn one_frame_is_only_ever_out_once() {
        let mut book = FrameBook::default();
        let Claim::New(first) = book.claim(key("a", 40_000), "main", FramePicture::default()) else { panic!() };
        // Rounding noise, and another player window showing the same file.
        assert_eq!(book.claim(key("a", 40_001), "player-1", FramePicture::default()), Claim::AlreadyOut(first.clone()));
        // The next frame, and the same time in another file, are other frames.
        assert!(matches!(book.claim(key("a", 56_667), "main", FramePicture::default()), Claim::New(_)));
        assert!(matches!(book.claim(key("b", 40_000), "main", FramePicture::default()), Claim::New(_)));
        // Closed, it can come out again — under a new label.
        book.remove(&first);
        assert!(matches!(book.claim(key("a", 40_000), "main", FramePicture::default()), Claim::New(l) if l != first));
    }

    #[test]
    fn a_rewritten_file_has_new_frames() {
        let mut book = FrameBook::default();
        let old = FrameKey { modified: Some(std::time::UNIX_EPOCH), ..key("a", 0) };
        assert!(matches!(book.claim(old, "main", FramePicture::default()), Claim::New(_)));
        let new = FrameKey { modified: Some(std::time::SystemTime::now()), ..key("a", 0) };
        assert!(matches!(book.claim(new, "main", FramePicture::default()), Claim::New(_)));
    }

    #[test]
    fn path_spelling_does_not_make_a_second_frame() {
        let a = FrameKey::new("C:\\Clips\\A.mp4", 5);
        let b = FrameKey::new("c:/clips/a.MP4", 5);
        assert_eq!(a.path, b.path);
    }

    #[test]
    fn the_limit_holds_and_a_duplicate_is_still_found_at_it() {
        let mut book = FrameBook::default();
        for i in 0..MAX_FRAMES as i64 {
            assert!(matches!(book.claim(key("a", i * 33_333), "main", FramePicture::default()), Claim::New(_)));
        }
        assert_eq!(book.claim(key("a", 9_999_999), "main", FramePicture::default()), Claim::Full);
        assert!(matches!(book.claim(key("a", 33_333), "main", FramePicture::default()), Claim::AlreadyOut(_)));
    }

    #[test]
    fn frames_line_up_at_one_size_without_covering_anything() {
        let mut taken: Vec<Rect> = Vec::new();
        for _ in 0..4 {
            let rect = place_frame(Some(PLAYER), &[HOME, Screen { work: SECOND, scale: 1.0 }], &taken, HD).unwrap();
            assert!(inside(&WORK, &rect) || inside(&SECOND, &rect), "off screen: {rect:?}");
            assert_eq!(rect.overlap(&PLAYER), 0.0, "covers the player: {rect:?}");
            assert!(taken.iter().all(|t| t.overlap(&rect) == 0.0), "covers a frame: {rect:?}");
            assert!((rect.w / rect.h - 16.0 / 9.0).abs() < 0.01);
            taken.push(rect);
        }
        assert!(inside(&WORK, &taken[0]), "the first opens on the player's monitor");
        assert!((taken[0].w - taken[1].w).abs() < 1.0 && (taken[1].w - taken[2].w).abs() < 1.0);
    }

    #[test]
    fn a_full_screen_still_takes_every_frame_and_spreads_them() {
        let maximized = Rect { x: 0.0, y: 0.0, w: 2560.0, h: 1400.0 };
        let mut taken: Vec<Rect> = Vec::new();
        for _ in 0..MAX_FRAMES {
            let rect = place_frame(Some(maximized), &[HOME], &taken, HD).unwrap();
            assert!(inside(&WORK, &rect));
            assert!(!taken.contains(&rect), "exactly on top of another frame");
            taken.push(rect);
        }
    }

    #[test]
    fn a_small_frame_is_not_blown_up_and_a_tall_one_fits() {
        let small = place_frame(Some(PLAYER), &[HOME], &[], (320.0, 240.0)).unwrap();
        assert_eq!((small.w, small.h), (320.0, 240.0));
        let tall = place_frame(Some(PLAYER), &[HOME], &[], (1080.0, 1920.0)).unwrap();
        assert!(inside(&WORK, &tall) && (tall.w / tall.h - 9.0 / 16.0).abs() < 0.01);
    }

    /// The user's desk: a 4K screen at 125% with a 1080p one at 100% to its left. A frame that
    /// had to go to the 1080p one was given the others' size in pixels, and Windows made it
    /// 1.25 times that when it was dragged back to them.
    const DESK: [Screen; 2] = [
        Screen { work: Rect { x: 0.0, y: 0.0, w: 3840.0, h: 2100.0 }, scale: 1.25 },
        Screen { work: Rect { x: -1920.0, y: 509.0, w: 1920.0, h: 1040.0 }, scale: 1.0 },
    ];

    #[test]
    fn a_frame_from_another_screen_matches_once_dragged_over() {
        // The player and one frame fill the 4K screen.
        let player = Rect { x: 0.0, y: 0.0, w: 3840.0, h: 1300.0 };
        let first = Rect { x: 8.0, y: 1310.0, w: 1305.0, h: 734.0 };
        let wall = Rect { x: 1320.0, y: 1310.0, w: 2520.0, h: 790.0 };
        let next = place_frame(Some(player), &DESK, &[wall, first], (3840.0, 2160.0)).unwrap();
        assert_eq!(screen_of(&DESK, &next).unwrap(), &DESK[1], "there is only room on the 1080p");
        let dragged = (next.w * 1.25, next.h * 1.25);
        assert!((dragged.0 - first.w).abs() < 1.0 && (dragged.1 - first.h).abs() < 1.0, "{dragged:?}");
    }

    #[test]
    fn a_dragged_frame_takes_the_size_of_the_frames_around_it() {
        let there = Rect { x: 100.0, y: 100.0, w: 1305.0, h: 734.0 };
        let elsewhere = Rect { x: -1900.0, y: 600.0, w: 600.0, h: 337.5 };
        let tall = Rect { x: 2000.0, y: 100.0, w: 400.0, h: 711.0 };
        let dragged = Rect { x: 1600.0, y: 900.0, w: 816.0, h: 459.0 };
        let among = |others: &[Rect], rect: &Rect| size_among(&DESK, &DESK[0], others, rect);
        assert_eq!(among(&[there, elsewhere, tall], &dragged), Some((1305.0, 734.0)));
        assert_eq!(among(&[elsewhere, tall], &dragged), None, "nothing of its shape on this screen");
        assert_eq!(among(&[there], &there), None, "it has that size already");
    }

    #[test]
    fn resizing_keeps_the_held_point_under_the_pointer() {
        let rect = Rect { x: 100.0, y: 100.0, w: 400.0, h: 200.0 };
        // Held at a quarter of its width, at the very top.
        let bigger = resized_under(&rect, (800.0, 400.0), (200.0, 100.0));
        assert_eq!(bigger, Rect { x: 0.0, y: 100.0, w: 800.0, h: 400.0 });
        // A pointer elsewhere moves it no further than its own edge.
        assert_eq!(resized_under(&rect, (200.0, 100.0), (9000.0, 0.0)).right(), rect.right());
    }

    #[test]
    fn the_png_survives_the_trip_to_the_clipboard_bitmap() {
        use super::super::{clipboard::dibv5_from_png, frames::encode_png};
        // 2x1: red, blue. The bitmap is BGRA after its 124-byte header.
        let png = encode_png(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
        assert_eq!(dibv5_from_png(&png).unwrap()[124..], [0, 0, 255, 255, 255, 0, 0, 255]);
        assert!(encode_png(2, 2, &[0; 4]).is_err(), "too few pixels");
    }
}

/// Bytes as a real ffmpeg 7 run on Windows writes them: header lines end in \r\n, progress
/// lines in a bare \r.
#[test]
fn transcode_progress_moves_while_ffmpeg_runs() {
    let log = b"Input #0, avi, from 'old.avi':\r\n  Duration: 00:00:08.00, start: 0.000000, \
bitrate: 700 kb/s\r\nframe=0 fps=0.0 time=N/A speed=N/A\r\
frame=50 fps=0.0 time=00:00:02.00 speed=4x\rframe=51 time=00:00:02.01 speed=4x\r\
frame=100 time=00:00:04.00 speed=4x\rframe=200 time=00:00:08.00 speed=4x\r\n";
    let mut seen = Vec::new();
    super::read_transcode_progress(&log[..], |pct| seen.push(pct));
    assert_eq!(seen, [25, 50, 99]);
}

/// Runs ffmpeg with `args`, writing `out`.
fn ffmpeg(args: &str, out: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y"])
        .args(args.split(' '))
        .arg(out)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg {args}");
}

#[test]
fn a_section_of_a_file_with_late_timestamps_is_cut_where_it_was_marked() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("late");
    let source = dir.join("late.webm");
    ffmpeg(
        "-f lavfi -i testsrc=size=320x240:rate=30:duration=6 -c:v libvpx -deadline realtime -g 15 -output_ts_offset 100",
        &source,
    );
    // The page's times are the file's own, 100-106. The second has A left at its default.
    for (name, start, end, length) in [("middle", 102.0, 105.0, 3.0), ("head", 0.0, 104.0, 4.0)] {
        let out = dir.join(format!("{name}.webm"));
        save_section_blocking(
            source.to_string_lossy().into(), start, end, out.to_string_lossy().into(), false, None, &no_recycle,
        )
        .expect("save");
        let got = duration_of(&out);
        assert!((got - length).abs() < 0.6, "{name}: {got}s, wanted {length}s");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_codec_the_container_cannot_hold_is_converted_instead_of_refused() {
    if !ffmpeg_available() {
        return;
    }
    let dir = test_dir("vp8");
    let source = dir.join("odd.webm");
    // An odd size too, as a recorded browser window easily has.
    ffmpeg("-f lavfi -i color=red:size=321x241:rate=30:duration=4 -c:v libvpx -deadline realtime", &source);
    let out = dir.join("cut.mp4");
    let note = save_section_blocking(
        source.to_string_lossy().into(), 1.0, 3.0, out.to_string_lossy().into(), false, None, &no_recycle,
    )
    .expect("save");
    assert!(note.contains("converted"), "{note}");
    assert_decodes_cleanly(&out);
    assert_no_scratch_left(&dir);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn only_conversion_leftovers_are_swept() {
    assert!(is_transcode_temp("vp-64908-1797912874875-1.mp4"));
    for name in ["vp-test-1-late", "vp-1-2.mp4", "vp-1-2-3-4.mp4", "vp-1-2-x.mp4", "vp-1--3.mp4", "vp-1-2-3.webm", "clip.mp4"] {
        assert!(!is_transcode_temp(name), "{name}");
    }
}

// ==============================
// Recent videos, and why a file cannot be read
// ==============================

mod recent_videos {
    use super::super::recent::{listed, remember};

    #[test]
    fn newest_first_and_each_file_once() {
        let mut videos = Vec::new();
        remember(&mut videos, r"C:\a\Clip.mp4", 1);
        remember(&mut videos, r"C:\a\other.mp4", 2);
        remember(&mut videos, "c:/a/clip.mp4", 3);
        let paths: Vec<_> = videos.iter().map(|video| (video.path.as_str(), video.opened_ms)).collect();
        assert_eq!(paths, [(r"c:\a\clip.mp4", 3), (r"C:\a\other.mp4", 2)]);
    }

    #[test]
    fn a_missing_file_is_left_out_but_not_forgotten() {
        let mut videos = Vec::new();
        for n in 0..100 {
            remember(&mut videos, &format!(r"C:\{n}.mp4"), n);
        }
        assert_eq!(videos.len(), 60);
        let shown = listed(videos.clone(), |path| path.to_str() != Some(r"C:\99.mp4"));
        assert_eq!((shown.len(), shown[0].path.as_str()), (20, r"C:\98.mp4"));
        assert_eq!(videos[0].path, r"C:\99.mp4");
    }
}

#[test]
fn an_unreadable_file_says_why() {
    let folder = std::env::temp_dir().join(format!("vp-problem-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("clip.mp4");
    assert!(file_problem(&file).unwrap().contains("moved, renamed or deleted"));
    fs::write(&file, b"").unwrap();
    assert!(file_problem(&file).unwrap().contains("empty"));
    fs::write(&file, b"video").unwrap();
    assert_eq!(file_problem(&file), None);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _held = fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
        assert!(file_problem(&file).unwrap().contains("another program"));
    }
    let _ = fs::remove_dir_all(&folder);
}
