import json,time,dataclasses,hashlib,datetime,subprocess,sys
from pathlib import Path
import ctranslate2,faster_whisper
from faster_whisper import WhisperModel,BatchedInferencePipeline
SOURCE=Path('/mnt/nas-storage/Footages/2026-10-28 15-29-24.mp4')
AUDIO=Path('/home/shisoft/.cache/wasmtime-meeting-transcriptions/2026-10-28/audio.wav')
OUT=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/reports/meeting-transcripts');OUT.mkdir(parents=True,exist_ok=True)
MODEL=Path('/home/shisoft/.cache/huggingface/hub/models--Systran--faster-whisper-large-v3/snapshots/edaa852ec7e145841d8ffdb056a99866b5f0a478')
base=OUT/SOURCE.stem
paths={s:base.with_suffix(s)for s in ['.txt','.srt','.segments.jsonl','.metadata.json']}
assert all(not p.exists()for p in paths.values()),paths
assert ctranslate2.get_cuda_device_count()>0,'CUDA is required'
def stamp(t,comma=False):
 n=round(t*1000);h,n=divmod(n,3600000);m,n=divmod(n,60000);s,ms=divmod(n,1000);return f'{h:02d}:{m:02d}:{s:02d}{","if comma else"."}{ms:03d}'
started=time.monotonic();print('loading local large-v3 CUDA float16',flush=True)
model=WhisperModel(str(MODEL),device='cuda',compute_type='float16',local_files_only=True,num_workers=1,cpu_threads=8)
pipeline=BatchedInferencePipeline(model=model)
segments,info=pipeline.transcribe(str(AUDIO),language='en',beam_size=5,temperature=0,word_timestamps=True,vad_filter=True,vad_parameters={'min_silence_duration_ms':500},batch_size=8,initial_prompt='WebAssembly, Wasmtime, Rust, Kotlin, OCaml, transactional memory, persistent objects, object IDs, garbage collection, MVCC, mark bits, worklist, snapshot, write-ahead log, checkpoint, recovery, Eliot.')
print('duration',info.duration,'speech',info.duration_after_vad,'device',model.model.device,flush=True)
count=cues=0;last=0.;flags=[];gaps=[];empty=[];last_progress=0
with paths['.txt'].open('x')as txt,paths['.srt'].open('x')as srt,paths['.segments.jsonl'].open('x')as raw:
 txt.write(f'Recording: {SOURCE.name}\nAutomatic local GPU transcript; no speaker diarization.\nModel: Systran/faster-whisper-large-v3; CUDA float16; English; beam 5; batch 8.\n\n')
 for segment in segments:
  record=dataclasses.asdict(segment);raw.write(json.dumps(record,ensure_ascii=False)+'\n');raw.flush()
  text=segment.text.strip();txt.write(f'[{stamp(segment.start)} --> {stamp(segment.end)}] {text}\n');txt.flush()
  if segment.start-last>30:gaps.append({'start':last,'end':segment.start,'seconds':segment.start-last})
  if segment.avg_logprob < -0.7 or segment.no_speech_prob > .6:flags.append({'start':segment.start,'end':segment.end,'avg_logprob':segment.avg_logprob,'no_speech_prob':segment.no_speech_prob})
  if not text:empty.append(segment.id)
  words=segment.words or []
  if words:
   group=[];start=words[0].start
   for i,word in enumerate(words):
    group.append(word.word)
    if len(''.join(group))>=80 or word.end-start>=7 or i==len(words)-1:
     cues+=1;srt.write(f'{cues}\n{stamp(start,True)} --> {stamp(max(word.end,start+.001),True)}\n{"".join(group).strip()}\n\n');group=[]
     if i+1<len(words):start=words[i+1].start
  elif text:
   cues+=1;srt.write(f'{cues}\n{stamp(segment.start,True)} --> {stamp(segment.end,True)}\n{text}\n\n')
  srt.flush();count+=1;last=segment.end
  if count%10==0 or time.monotonic()-last_progress>20:
   print('segments',count,'at',stamp(last),'elapsed',round(time.monotonic()-started,1),flush=True);last_progress=time.monotonic()
meta={'source':str(SOURCE),'source_bytes':SOURCE.stat().st_size,'source_mtime_ns':SOURCE.stat().st_mtime_ns,'transcribed_on':str(datetime.date.today()),'model':'Systran/faster-whisper-large-v3','model_revision':MODEL.name,'device':model.model.device,'compute_type':'float16','faster_whisper':faster_whisper.__version__,'ctranslate2':ctranslate2.__version__,'language':'en','duration_seconds':info.duration,'speech_seconds':info.duration_after_vad,'last_segment_end':last,'segments':count,'subtitle_cues':cues,'elapsed_seconds':time.monotonic()-started,'speaker_diarization':False,'manual_verification':False,'review_flags':flags,'gaps_over_30s':gaps,'empty_segments':empty,'configuration':{'beam_size':5,'batch_size':8,'temperature':0,'word_timestamps':True,'vad_min_silence_ms':500},'transcript_sha256':hashlib.file_digest(paths['.txt'].open('rb'),'sha256').hexdigest(),'script_sha256':hashlib.file_digest(Path(__file__).open('rb'),'sha256').hexdigest()}
paths['.metadata.json'].write_text(json.dumps(meta,indent=2)+'\n')
print('COMPLETE',json.dumps({k:meta[k]for k in ['segments','last_segment_end','duration_seconds','elapsed_seconds','device']}),flush=True)
