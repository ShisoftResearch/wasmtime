# Meeting transcripts

Local GPU transcriptions from `/mnt/nas-storage/Footages`. The October 7, 8
and 14 recordings were transcribed on 2026-10-21; the newly available October 28
recording was transcribed on 2026-10-28. November 2 and 4 were transcribed
on November 9, 2026. No audio was uploaded.

| Recording | Audio duration | Segments | Subtitle cues |
| --- | --- | ---: | ---: |
| `2026-10-07 15-41-03.mp4` | 1:37:36.789 | 176 | 1145 |
| `2026-10-08 20-05-45.mp4` | 1:08:17.237 | 129 | 884 |
| `2026-10-14 15-38-11.mp4` | 1:02:54.336 | 119 | 791 |
| `2026-10-28 15-29-24.mp4` | 1:25:43.189 | 149 | 693 |
| `2026-11-02 10-06-24.mp4` | 28:01.131 | 14 | 76 |
| `2026-11-04 15-45-01.mp4` | 1:07:27.680 | 134 | 711 |
| `2026-11-11 15-36-49.mp4` | 1:50:36.181 | 204 | 1123 |

Each recording has four files here:

- `.txt`: readable transcript with recording-relative timestamps.
- `.srt`: word-aligned subtitles; historical October outputs were also saved beside the NAS videos. New November files are stored here and copied beside their NAS videos without overwriting existing sidecars.
- `.segments.jsonl`: original ASR segments, word timings, and confidence data.
- `.metadata.json`: model revision, CUDA configuration, coverage, and review flags.

These are automatic transcripts without speaker diarization or a full manual
audio review. Acronyms, names, and technical homophones can be wrong. The
`no_speech_prob` review flags are model scores, not findings that a passage is
incorrect. Discussion notes interpret the relevant passages rather than silently
editing the raw transcript.

## Garbage collector passages

| Meeting | Timestamp | Subject |
| --- | --- | --- |
| October 7 | 10:20–14:28 | Persistence is reachability from persistent roots; stable identity when storage changes |
| October 7 | 34:43–49:15 | Rebuilding the object table, durable completed-GC information, bitmap checkpoints and changes since the checkpoint |
| October 7 | 51:50–1:04:43 | Incremental tracing, mark bits, gray worklist, transactional progress deltas, allocations and competing transactions |
| October 7 | 1:05:20–1:12:53 | Simple tracing is an acceptable fallback; thesis focus is substitutable system components rather than maximum GC performance |
| October 8 | 18:05–32:44 | Transactional versus persistent objects; reopening stores, types, functions, and module identities |
| October 8 | 34:10–47:18 | Sharing generated transactional Wasm with the reference-interpreter work; next GC work |
| October 14 | 38:17–43:06 | Scope choice and an offline collector as a fallback |
| October 14 | 43:45–46:56 | Bounded GC transactions over mark bits and a worklist |
| October 14 | 47:37–54:37 | Concurrent mutators, previous committed versions, new-object retention, and snapshot-at-the-beginning reasoning |
| October 14 | 54:38–57:25 | Separate marking from block evacuation and object-table updates |
| October 14 | 57:29–1:01:36 | Correctness checking, basic incremental tracing rather than LXR, and compiler/GC work items |

The October 28 GC passages are:

| Timestamp | Subject |
| --- | --- |
| 22:29–33:44 | Resumable increments, batched write-ahead logging, object payloads versus publication records, rebuild versus undo |
| 35:35–43:01 | Full-RAM mark state, retained log growth, checkpointing marks and pending scans |
| 43:56–57:58 | Transactions between increments, ragged committed-version views, possible read protection, safety and progress |
| 58:35–1:03:38 | Offline baseline versus the preferred autonomous operating goal; optional ID renumbering |
| 1:04:07–1:08:46 | Optional byte marks and object-table locality |
| 1:09:26–1:14:34 | Persistent types, reference-field layouts, array lengths and module/store type binding |
| 1:15:46–1:24:49 | Requested algorithm design document: abstractions, data structures, update rules and pseudocode |

The October 14 remark about a snapshot per increment is exploratory, not a
complete algorithm. The design discussion explains why changing the snapshot
between increments needs additional coordination.

## Transcription configuration

The cached `Systran/faster-whisper-large-v3` model revision is
`edaa852ec7e145841d8ffdb056a99866b5f0a478`. Inference used the local RTX 5090,
CUDA FP16, faster-whisper 1.2.1, CTranslate2 4.8.1, batch size 8, English,
beam size 5, temperature 0, word timestamps, and voice activity detection with
a 500 ms minimum silence. Audio was decoded locally to mono 16 kHz PCM.
Technical vocabulary hints were supplied, not proposed GC conclusions.

The local job script and execution log are under
`/tmp/transactional-gc-meetings-2026-10-21/`. Source videos were not changed;
new SRT sidecars were created without overwriting existing files.

The companion analysis is
`docs/shisoft/2026-10-21-transactional-gc-meeting-design.md`.

## October 28 follow-up

The new recording's audio was decoded to mono 16 kHz PCM and transcribed with
the same cached large-v3 revision on the RTX 5090, CUDA FP16, beam 5, batch 8,
English, temperature 0 and word timestamps. Inference took 121.9 seconds.
`2026-10-28-validation.json` records timing/coverage and unchanged-source checks;
the metadata includes the source video SHA-256. The focused `.review.json`
contains a second automatic decode around 1:07:20–1:10:00, including a warning
about repetition in that secondary decoder. The primary raw transcript was not
silently rewritten.

The reproducibility script is `transcribe_2026_10_28.py`; extracted PCM and the
execution log remain in
`/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-10-28/`.

The new analysis is
`docs/shisoft/2026-10-28-gc-meeting-follow-up.md` in the persistent-GC worktree.
It compares the meeting with commit `8a7e9d98d9` and distinguishes implemented
quiescent behavior from the proposed next interleaving phase. It does not
reintroduce the historical directory/cache targets in the October 21 proposal.

## November review

The November 2 recording is teaching/grading administration. It contributes no
transactional-Wasm work items. November 4 covers the thesis contribution and
flexibility/performance evaluation (07:18–18:53), design ownership/readability
(20:34–26:39), persistent-module specification and A+B/A+C sharing
(39:27–49:47), and retained-version/deleted-reference GC reasoning (50:19–1:04:29).

[The project follow-up](../../docs/shisoft/2026-11-09-november-recording-follow-up.md)
separates new specification/evaluation work from GC mechanisms already covered
by the retained-E implementation. The prior completion report remains the
October 28 batch's evidence.

`transcribe_2026_11_recent.py` uses the cached CUDA FP16 model. Raw text/segments
and source hashes remain unchanged. `format_validate_2026_11.py` regroups the
same words at long silences, keeping subtitles at most seven seconds. The table
uses these formatted cue counts; the metadata's original `subtitle_cues` field
belongs to the primary ASR, while `subtitle_postprocessing.subtitle_cues`
describes the current SRT. `2026-11-recordings-validation.json` records the checks.
November 2 has one VAD-joined segment spanning a long silent interval; its word
and subtitle timings provide the more precise locations.

The November 4 `.review.json` preserves a separate unbatched, no-VAD decode
at 51:30–55:30. It recovers the latest-committed-view hypothesis omitted in the
primary VAD gap; it is an automatic cross-check, not a silent correction of the
raw transcript or a manual full-audio verification. The sole low-confidence
primary segment around 19:04 is not used for a technical requirement.

Extracted audio, original pre-regrouping SRTs and execution logs are under
`/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-11-review/`.

## November 11 review

The November 11 recording covers lost-write testing, GC old-version barriers,
parallel work distribution, model-to-code fidelity, and direct offsets across
transaction updates and GC movement. See the
[discussion notes](../../docs/shisoft/2026-11-11-meeting-follow-up.md).

The primary large-v3 CUDA FP16 decode took 155.1 seconds and produced 10,794
words. `2026-11-11-validation.json` records unchanged-source and timing checks.
The primary text and segments are unchanged. A separate no-VAD review of
20:10–21:20 recovers wording omitted around 20:25–20:58; it is available as
`.review.json` and `.review.txt`, with a separate provenance file. Subtitles
preserve primary ASR words and are also saved beside the NAS video. One word
timing spans a pause, giving a longest cue of 11.7 seconds. No full manual
audio verification or speaker diarization is claimed.
