#!/usr/bin/env python3
"""Build the pinned upstream LazyFS in a user cache, without system installs.

Run with Python 3. Requires cmake, C++17 compiler, dpkg-deb, apt-get and network.
This provisions the executable only; qualification results are separate evidence.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import urllib.request

REVISION = '3edad01aa936b81fed9bd64e47e725fc5ef6c977'
ARTIFACTS = [
    ('lazyfs.tar.gz', f'https://codeload.github.com/dsrhaslab/lazyfs/tar.gz/{REVISION}',
     '9c5004c4f704f059120daa2934a38a45002bda67ebd9e2d16a066a3499f5959d'),
    ('spdlog.tar.gz', 'https://codeload.github.com/gabime/spdlog/tar.gz/refs/tags/v1.10.0',
     '697f91700237dbae2326b90469be32b876b2b44888302afbc7aceb68bcfe8224'),
    ('toml11.tar.gz', 'https://codeload.github.com/ToruNiina/toml11/tar.gz/refs/tags/v3.7.1',
     'afeaa9aa0416d4b6b2cd3897ca55d9317084103077b32a852247d8efd4cf6068'),
]
# libfuse3-dev must match the installed libfuse3 runtime, so it is pinned per
# Ubuntu release. Headers come from it; LazyFS links the system libfuse3.
FUSE_PROFILES = {
    '26.04': ('3.18.2-1',
              'bd8bebe5791e2b55529d190a073ee89a94790d36791c83d55adbf81384ad0166'),
    '24.04': ('3.14.0-5build1',
              'cfa8460d23b5143d14bb336b3008784df72a5e9fc32057ec1dc85beadca9aecb'),
}


def fuse_profile():
    release = None
    for line in Path('/etc/os-release').read_text().splitlines():
        if line.startswith('VERSION_ID='):
            release = line.split('=', 1)[1].strip('"')
    if release not in FUSE_PROFILES:
        raise RuntimeError(f'no pinned libfuse3-dev for Ubuntu {release!r}')
    version, digest = FUSE_PROFILES[release]
    return f'libfuse3-dev_{version}_amd64.deb', version, digest


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def verify(path, expected):
    actual = sha(path)
    if actual != expected:
        raise RuntimeError(f'{path}: SHA-256 {actual}, expected {expected}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cache', type=Path,
                        default=Path.home()/'.cache/wasmtime-lazyfs-failures')
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    cache = args.cache.resolve()
    cache.mkdir(parents=True, exist_ok=True)
    commands = []

    def run(argv, log):
        argv = list(map(str, argv))
        commands.append(argv)
        with (cache/log).open('w') as output:
            subprocess.run(argv, cwd=cache, stdout=output,
                           stderr=subprocess.STDOUT, check=True)

    for name, url, digest in ARTIFACTS:
        archive = cache/name
        if not archive.exists():
            partial = archive.with_suffix('.partial')
            urllib.request.urlretrieve(url, partial)
            verify(partial, digest)
            partial.replace(archive)
        verify(archive, digest)
        with tarfile.open(archive) as source:
            root = source.getmembers()[0].name.split('/')[0]
            if not (cache/root).exists():
                source.extractall(cache, filter='data')

    # This package supplies headers and the static library; extract, never install.
    DEB, fuse_version, DEB_SHA = fuse_profile()
    if not (cache/DEB).exists():
        run(['apt-get', 'download', f'libfuse3-dev={fuse_version}'], 'fuse-download.log')
    verify(cache/DEB, DEB_SHA)
    run(['dpkg-deb', '-x', cache/DEB, cache/'deps'], 'fuse-extract.log')
    source = cache/f'lazyfs-{REVISION}'
    pcache = source/'libs/libpcache'
    run(['cmake', '-S', pcache, '-B', pcache/'build',
         '-DCMAKE_POLICY_VERSION_MINIMUM=3.5',
         f'-DFETCHCONTENT_SOURCE_DIR_SPDLOG={cache}/spdlog-1.10.0',
         f'-DFETCHCONTENT_SOURCE_DIR_TOML={cache}/toml11-3.7.1'], 'pcache-configure.log')
    run(['cmake', '--build', pcache/'build', f'-j{args.jobs}'], 'pcache-build.log')
    lazyfs = source/'lazyfs'
    run(['cmake', '-S', lazyfs, '-B', lazyfs/'build', '-DLAZYFS_BUILD_TESTS=OFF',
         f'-DCMAKE_CXX_FLAGS=-I{cache}/deps/usr/include -I{cache}/spdlog-1.10.0/include -I{cache}/toml11-3.7.1',
         f'-DCMAKE_EXE_LINKER_FLAGS=-L{cache}/deps/usr/lib/x86_64-linux-gnu'],
        'lazyfs-configure.log')
    run(['cmake', '--build', lazyfs/'build', f'-j{args.jobs}'], 'lazyfs-build.log')
    binary = lazyfs/'build/lazyfs'
    libraries = [pcache/'build/libpcache.so.0',
                 pcache/'build/_deps/spdlog-build/libspdlog.a',
                 cache/'deps/usr/lib/x86_64-linux-gnu/libfuse3.a',
                 Path('/usr/bin/fusermount3')]
    manifest = {
        'upstream': 'https://github.com/dsrhaslab/lazyfs', 'revision': REVISION,
        'source': str(source), 'binary': str(binary),
        'downloads': [{'file': name, 'url': url, 'sha256': digest}
                      for name, url, digest in ARTIFACTS] +
                     [{'file': DEB, 'package': f'libfuse3-dev={fuse_version}', 'sha256': DEB_SHA}],
        'built_sha256': {str(p): sha(p) for p in [binary, *libraries]},
        'commands': commands,
        'tools': {tool: subprocess.check_output([tool, '--version'], text=True).splitlines()[0]
                  for tool in ['cmake', 'c++', 'dpkg-deb']},
        'ldd': subprocess.check_output(['ldd', binary], text=True),
        'qualification': 'not performed by setup.py',
    }
    (cache/'build-manifest.json').write_text(json.dumps(manifest, indent=2)+'\n')
    print(binary)


if __name__ == '__main__':
    main()
