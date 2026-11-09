"""Break captions at long silence gaps; retain original words and ASR files."""
from pathlib import Path
import hashlib
import json

ROOT = Path(__file__).resolve().parent
CACHE = Path('/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-11-review')

def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

def stamp(t):
    h, n = divmod(round(t * 1000), 3600000)
    m, n = divmod(n, 60000)
    s, ms = divmod(n, 1000)
    return f'{h:02d}:{m:02d}:{s:02d},{ms:03d}'

results = []
for stem in ['2026-11-02 10-06-24', '2026-11-04 15-45-01']:
    meta_path = ROOT / (stem + '.metadata.json')
    meta = json.loads(meta_path.read_text())
    assert 'subtitle_postprocessing' not in meta, 'already processed'
    rows = [json.loads(line) for line in (ROOT / (stem + '.segments.jsonl')).read_text().splitlines()]
    for suffix, expected in meta['outputs_sha256'].items():
        assert digest(ROOT / (stem + suffix)) == expected
    original = ROOT / (stem + '.srt')
    backup = CACHE / (stem + '.raw-asr.srt')
    with backup.open('xb') as stream:
        stream.write(original.read_bytes())
    groups = []
    anomalies = []
    long_segments = []
    for segment in rows:
        if segment['end'] - segment['start'] > 60:
            long_segments.append([segment['start'], segment['end']])
        group = []
        for word in segment.get('words', []):
            if not segment['start']-.05 <= word['start'] <= word['end'] <= segment['end']+.05:
                anomalies.append(word)
            if group and (word['start'] - group[-1]['end'] > 1 or word['end'] - group[0]['start'] > 7
                          or len(''.join(w['word'] for w in group)) >= 80):
                groups.append(group); group = []
            group.append(word)
        if group: groups.append(group)
    assert not anomalies, anomalies
    blocks = []
    max_duration = 0.0
    for i, group in enumerate(groups, 1):
        start, end = group[0]['start'], max(group[-1]['end'], group[0]['start']+.001)
        max_duration = max(max_duration, end-start)
        blocks.append(f'{i}\n{stamp(start)} --> {stamp(end)}\n'+''.join(w['word'] for w in group).strip())
    original.write_text('\n\n'.join(blocks)+'\n')
    assert sum(len(g) for g in groups) == sum(len(s.get('words', [])) for s in rows)
    meta['primary_asr_outputs_sha256'] = dict(meta['outputs_sha256'])
    meta['outputs_sha256']['.srt'] = digest(original)
    meta['subtitle_postprocessing'] = {'script': Path(__file__).name, 'script_sha256': digest(Path(__file__)),
        'original_srt':str(backup), 'original_srt_sha256':digest(backup),
        'method':'Regroup unchanged ASR words at >1s silence, 7s duration or 80 characters; raw TXT/segments unchanged',
        'subtitle_cues':len(groups), 'max_cue_seconds':max_duration}
    meta_path.write_text(json.dumps(meta, indent=2)+'\n')
    results.append({'recording':stem+'.mp4', 'source_unchanged_during_asr':meta['source_unchanged'],
        'device':meta['device'], 'source_sha256':meta['source_sha256'], 'segments':len(rows),
        'words':sum(len(s.get('words', [])) for s in rows), 'subtitle_cues':len(groups),
        'max_subtitle_seconds':max_duration, 'segment_timestamp_anomalies':meta['timestamp_anomalies'],
        'word_timestamp_anomalies':anomalies, 'vad_joined_segments_over_60s':long_segments,
        'media_duration_seconds':meta['media_duration_seconds'], 'last_speech_end':meta['last_segment_end'],
        'trailing_seconds':meta['media_duration_seconds']-meta['last_segment_end'],
        'review_note':'Automatic transcription; no full manual audio verification. Word timings handle silence inside VAD-joined segments.'})
(ROOT / '2026-11-recordings-validation.json').write_text(json.dumps(results, indent=2)+'\n')
print(json.dumps(results, indent=2))
