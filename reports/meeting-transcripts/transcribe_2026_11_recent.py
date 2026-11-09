"""Local CUDA transcription of the two recordings after the October 28 review."""
import dataclasses
import datetime
import hashlib
import json
from pathlib import Path
import subprocess
import time

import ctranslate2
import faster_whisper
from faster_whisper import BatchedInferencePipeline, WhisperModel

ROOT = Path(__file__).resolve().parent
CACHE = Path('/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-11-review')
MODEL = Path('/home/shisoft/.cache/huggingface/hub/models--Systran--faster-whisper-large-v3/snapshots/edaa852ec7e145841d8ffdb056a99866b5f0a478')
SOURCES = [Path('/mnt/nas-storage/Footages') / name for name in
           ['2026-11-02 10-06-24.mp4', '2026-11-04 15-45-01.mp4']]

def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

def stamp(seconds, comma=False):
    hours, remainder = divmod(round(seconds * 1000), 3600000)
    minutes, remainder = divmod(remainder, 60000)
    seconds, millis = divmod(remainder, 1000)
    return f'{hours:02d}:{minutes:02d}:{seconds:02d}{"," if comma else "."}{millis:03d}'

assert ctranslate2.get_cuda_device_count() > 0, 'GPU transcription requires CUDA'
ROOT.mkdir(parents=True, exist_ok=True)
CACHE.mkdir(parents=True, exist_ok=True)
for source in SOURCES:
    assert all(not (ROOT / (source.stem + suffix)).exists() for suffix in
               ['.txt', '.srt', '.segments.jsonl', '.metadata.json'])
print('Loading cached large-v3 on CUDA float16', flush=True)
model = WhisperModel(str(MODEL), device='cuda', compute_type='float16',
                     local_files_only=True, num_workers=1, cpu_threads=8)
pipeline = BatchedInferencePipeline(model=model)
gpu = subprocess.check_output(['nvidia-smi', '--query-gpu=name', '--format=csv,noheader'], text=True).strip()
for source in SOURCES:
    started = time.monotonic()
    before = (source.stat().st_size, source.stat().st_mtime_ns, digest(source))
    audio = CACHE / (source.stem + '.wav')
    subprocess.run(['ffmpeg', '-nostdin', '-n', '-v', 'error', '-i', str(source),
                    '-vn', '-ac', '1', '-ar', '16000', '-c:a', 'pcm_s16le', str(audio)], check=True)
    probe = json.loads(subprocess.check_output(['ffprobe', '-v', 'error', '-show_entries',
                      'format=duration', '-of', 'json', str(source)], text=True))
    paths = {suffix: ROOT / (source.stem + suffix) for suffix in
             ['.txt', '.srt', '.segments.jsonl', '.metadata.json']}
    asr_started = time.monotonic()
    segments, info = pipeline.transcribe(str(audio), language='en', beam_size=5, temperature=0,
        word_timestamps=True, vad_filter=True, vad_parameters={'min_silence_duration_ms': 500},
        batch_size=8, initial_prompt='WebAssembly, Wasmtime, Rust, Kotlin, OCaml, transactional memory, persistent objects, object IDs, garbage collection, MVCC, mark bits, worklist, snapshot, write-ahead log, checkpoint, recovery, Eliot.')
    print('Transcribing', source.name, 'duration', info.duration, 'device', model.model.device, flush=True)
    count = cues = words_count = 0
    last = 0.0
    flags, gaps, invalid_times = [], [], []
    with paths['.txt'].open('x') as txt, paths['.srt'].open('x') as srt, paths['.segments.jsonl'].open('x') as raw:
        txt.write(f'Recording: {source.name}\nAutomatic local GPU transcript; no speaker diarization or full manual audio verification.\nModel: faster-whisper large-v3; CUDA float16; English; beam 5; batch 8.\n\n')
        for segment in segments:
            raw.write(json.dumps(dataclasses.asdict(segment), ensure_ascii=False) + '\n'); raw.flush()
            text = segment.text.strip()
            txt.write(f'[{stamp(segment.start)} --> {stamp(segment.end)}] {text}\n'); txt.flush()
            if segment.start < last - .05 or segment.end < segment.start:
                invalid_times.append({'id': segment.id, 'start': segment.start, 'end': segment.end, 'previous_end': last})
            if segment.start - last > 30:
                gaps.append({'start': last, 'end': segment.start})
            if segment.avg_logprob < -.7 or segment.no_speech_prob > .6:
                flags.append({'start': segment.start, 'end': segment.end, 'avg_logprob': segment.avg_logprob, 'no_speech_prob': segment.no_speech_prob})
            words = segment.words or []
            words_count += len(words)
            group = []
            start = segment.start
            for i, word in enumerate(words):
                if not group: start = word.start
                group.append(word.word)
                if len(''.join(group)) >= 80 or word.end - start >= 7 or i == len(words) - 1:
                    cues += 1
                    srt.write(f'{cues}\n{stamp(start, True)} --> {stamp(max(word.end, start+.001), True)}\n{"".join(group).strip()}\n\n')
                    group = []
            if not words and text:
                cues += 1
                srt.write(f'{cues}\n{stamp(segment.start, True)} --> {stamp(segment.end, True)}\n{text}\n\n')
            srt.flush()
            last = segment.end
            count += 1
            if count % 10 == 0: print(source.name, 'segments', count, 'at', stamp(last), flush=True)
    asr_seconds = time.monotonic() - asr_started
    after = (source.stat().st_size, source.stat().st_mtime_ns, digest(source))
    assert before == after, 'source video changed during transcription'
    metadata = {'source': str(source), 'source_bytes': before[0], 'source_mtime_ns': before[1],
        'source_sha256': before[2], 'source_unchanged': True, 'audio_sha256': digest(audio),
        'model': 'Systran/faster-whisper-large-v3', 'model_revision': MODEL.name,
        'device': model.model.device, 'compute_type': 'float16', 'gpu': gpu,
        'faster_whisper': faster_whisper.__version__, 'ctranslate2': ctranslate2.__version__,
        'configuration': {'language':'en', 'beam_size':5, 'batch_size':8, 'temperature':0,
                          'word_timestamps':True, 'vad_min_silence_ms':500},
        'media_duration_seconds': float(probe['format']['duration']), 'audio_duration_seconds': info.duration,
        'speech_seconds': info.duration_after_vad, 'last_segment_end':last, 'segments':count,
        'words':words_count, 'subtitle_cues':cues, 'asr_seconds':asr_seconds,
        'total_seconds':time.monotonic()-started, 'timestamp_anomalies':invalid_times,
        'review_flags':flags, 'gaps_over_30_seconds':gaps, 'full_manual_audio_review':False,
        'speaker_diarization':False, 'generated_at':datetime.datetime.now().astimezone().isoformat(),
        'script_sha256':digest(Path(__file__)),
        'outputs_sha256':{suffix:digest(paths[suffix]) for suffix in ['.txt','.srt','.segments.jsonl']}}
    paths['.metadata.json'].write_text(json.dumps(metadata, indent=2) + '\n')
    print('COMPLETE', source.name, count, 'segments', round(asr_seconds, 1), 'seconds', flush=True)
