#!/bin/bash
# la-cc.sh: linker wrapper (named *cc so that rustc keeps the gcc linker flavor; a name ending in -ld makes it pass raw ld options) (CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER) for layout attribution.
# Links every output exactly as rustc asks, with rust-lld (-fuse-ld=lld -B<gcc-ld>, rustc 1.100's default anyway).
# For the harness binary (output .../wasmtime_offset_read_cost, cargo 1.100 build-dir layout, or deps/...-<hash>) it then relinks the same inputs once per seed in
# LA_SEEDS with -Wl,--shuffle-sections='*=<seed>' (lld: shuffle input sections before placing them; rustc emits one
# section per function and per data object), and copies the results to $LA_OUT/$LA_TAG-s<seed>; the unshuffled
# link is $LA_OUT/$LA_TAG-s0. The link command is logged to $LA_OUT/$LA_TAG.linkargs. Codegen is untouched: only
# the order of input sections in the output differs between seeds.
set -u
GCCLD=${LA_GCCLD:-$HOME/.rustup/toolchains/1.100-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld}
args=("$@"); out=""
for ((i = 0; i < ${#args[@]}; i++)); do [ "${args[$i]}" = "-o" ] && out="${args[$((i + 1))]}"; done
cc "${args[@]}" -fuse-ld=lld "-B$GCCLD" || exit $?
case "$(basename "$out")" in wasmtime_offset_read_cost | wasmtime_offset_read_cost-*) ;; *) exit 0 ;; esac
[ -n "${LA_OUT:-}" ] && [ -n "${LA_TAG:-}" ] || exit 0
mkdir -p "$LA_OUT"
printf '%q ' cc "${args[@]}" -fuse-ld=lld "-B$GCCLD" > "$LA_OUT/$LA_TAG.linkargs"; echo >> "$LA_OUT/$LA_TAG.linkargs"
cp "$out" "$LA_OUT/$LA_TAG-s0"
for s in ${LA_SEEDS:-}; do
  cc "${args[@]}" -fuse-ld=lld "-B$GCCLD" "-Wl,--shuffle-sections=*=$s" -o "$out.la-s$s" || exit $?
  mv "$out.la-s$s" "$LA_OUT/$LA_TAG-s$s"
done
exit 0
