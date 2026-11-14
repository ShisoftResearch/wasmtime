#!/usr/bin/env python3
"""Fetch, verify, patch and build the pinned test-only x86 TCG emulator."""
import argparse, hashlib, json, os, pathlib, shutil, subprocess, sys, tarfile, urllib.request
HERE=pathlib.Path(__file__).resolve().parent
PIN='d986b2f591c00cbf4e676863ba8199523ceda3f0'
CACHE=pathlib.Path('/home/shisoft/.cache/wasmtime-cxl-failures/qemu')
SOURCES=[('source','CXLMemUring/qemu',PIN,'a555bcf328b8057810424a532bc147bbcb6b8e8c86ef213194e29ec384edfe65'),
('keycodemapdb','qemu/keycodemapdb','f5772a62ec52591ff6870b7e8ef32482371f22c6','d014b53382dbb17b8196ad12f50de7f20d0ef1b9f7d54b0be51a6cbb14209195'),
('berkeley-softfloat-3','qemu/berkeley-softfloat-3','b64af41c3276f97f0e181920400ee056b9c88037','faae889814ea6a292f7ca03d9b36e6c7e95bab2a64777804883cc822b8d48757'),
('berkeley-testfloat-3','qemu/berkeley-testfloat-3','e7af9751d9f9fd3b47911f51a5cfd08af256a9ab','e7a09d51dc7e96cb8422c919c85fc3833d4f788567638c9162ef5cd7db59b1df')]
def main():
 p=argparse.ArgumentParser(description=__doc__); p.add_argument('--jobs',type=int,default=8); a=p.parse_args()
 if sys.byteorder!='little' or os.uname().machine!='x86_64': raise SystemExit('native packed wire requires little-endian x86_64 host')
 CACHE.mkdir(parents=True,exist_ok=True); src=CACHE/('qemu-cxl-type2-'+PIN); provenance=[]
 for name,repo,rev,expected in SOURCES:
  archive=CACHE/(name+'.tar.gz'); url=f'https://codeload.github.com/{repo}/tar.gz/{rev}'
  if not archive.exists(): urllib.request.urlretrieve(url,archive)
  digest=hashlib.sha256(archive.read_bytes()).hexdigest()
  if expected and digest!=expected: raise SystemExit('SHA256 mismatch: '+name)
  provenance.append(dict(name=name,repository=repo,revision=rev,sha256=digest,url=url))
  dest=src if name=='source' else src/'subprojects'/name
  if not dest.exists():
   with tarfile.open(archive) as t:
    top=t.getmembers()[0].name.split('/')[0]; t.extractall(CACHE,filter='data')
   extracted=CACHE/top
   if extracted!=dest: extracted.rename(dest)
  package=src/'subprojects/packagefiles'/name
  if package.is_dir(): shutil.copytree(package,dest,dirs_exist_ok=True)
 marker=src/'.cxl-persistence-patch-sha256'; digest=hashlib.sha256((HERE/'persistence.patch').read_bytes()).hexdigest()
 if not marker.exists():
  # A manual preparation may have already applied this exact patch.
  reverse=subprocess.run(['patch','--dry-run','-R','-p1','-i',str(HERE/'persistence.patch')],cwd=src,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  if reverse.returncode: subprocess.run(['patch','--batch','-p1','-i',str(HERE/'persistence.patch')],cwd=src,check=True)
  marker.write_text(digest)
 elif marker.read_text()!=digest: raise SystemExit('patch changed: use a fresh cached source extraction')
 build=CACHE/'build'; build.mkdir(exist_ok=True)
 flags=['--target-list=x86_64-softmmu','--disable-werror','--disable-docs','--disable-gtk','--disable-sdl','--disable-vnc','--disable-tools','--disable-user','--disable-kvm','--disable-xen','--disable-opengl','--disable-virglrenderer','--disable-slirp','--disable-plugins','--disable-guest-agent','--disable-download','--enable-tcg']
 subprocess.run([str(src/'configure'),*flags],cwd=build,check=True)
 subprocess.run(['ninja',f'-j{a.jobs}','qemu-system-x86_64'],cwd=build,check=True)
 (CACHE/'provenance.json').write_text(json.dumps(dict(sources=provenance,patch_sha256=digest,configure=flags),indent=2))
 print(build/'qemu-system-x86_64')
if __name__=='__main__': main()
