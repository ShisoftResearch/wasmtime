import dataclasses,json,wave,time,hashlib
from pathlib import Path
import numpy as np
from faster_whisper import WhisperModel
base=Path('/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-11-11')
audio=base/'2026-11-11 15-36-49.wav'
start,end=1210.,1280.
with wave.open(str(audio)) as f:
    assert f.getnchannels()==1 and f.getsampwidth()==2 and f.getframerate()==16000
    f.setpos(int(start*16000));samples=np.frombuffer(f.readframes(int((end-start)*16000)),dtype=np.int16).astype(np.float32)/32768
model=WhisperModel('/home/shisoft/.cache/huggingface/hub/models--Systran--faster-whisper-large-v3/snapshots/edaa852ec7e145841d8ffdb056a99866b5f0a478',device='cuda',compute_type='float16',local_files_only=True,cpu_threads=4)
t=time.monotonic();rows=[]
segments,info=model.transcribe(samples,language='en',beam_size=5,temperature=0,word_timestamps=True,vad_filter=False,condition_on_previous_text=False)
for s in segments:
    d=dataclasses.asdict(s);d['start']+=start;d['end']+=start
    for w in d.get('words') or []:w['start']+=start;w['end']+=start
    rows.append(d)
out={'source_audio':str(audio),'source_audio_sha256':hashlib.file_digest(audio.open('rb'),'sha256').hexdigest(),'clip_seconds':[start,end],'method':'separate nonbatched large-v3 CUDA float16 no-VAD review; automatic, not manual; primary transcript unchanged','asr_seconds':time.monotonic()-t,'segments':rows}
p=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/meeting-2026-11-11/reports/meeting-transcripts/2026-11-11 15-36-49.review.json');p.write_text(json.dumps(out,indent=2)+'\n')
print(json.dumps({'seconds':out['asr_seconds'],'text':[(s['start'],s['end'],s['text']) for s in rows]}))
