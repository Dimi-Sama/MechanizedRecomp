#!/usr/bin/env bash
# build_probe.sh SDK OUT: builds a program for the PS5 out of probe.c, cpu_probe.c and rust_probe. Runs in Git Bash on Windows.
# SDK is the unpacked ps5-payload-sdk (tried with v0.45), OUT the ELF file to write. Needs LLVM and Rust with the component rust-src.
# To start it on a console with a payload loader: send the file to its port 9021. It shows a notification and ends.
set -euo pipefail
[ $# = 2 ] || { sed -n 2,4p "$0"; exit 2; }
path() { if command -v cygpath >/dev/null; then cygpath -m "$1"; else realpath -m "$1"; fi; }
sdk=$(path "$1"); out=$(path "$2"); here=$(path "$(dirname "$0")"); work=$here/rust_probe/target/link
PATH=$PATH:"/c/Program Files/LLVM/bin"
mkdir -p "$work"
(cd "$here/rust_probe" && RUSTC_BOOTSTRAP=1 RUSTFLAGS="-Z tls-model=emulated -C relocation-model=pic -C target-cpu=znver2 --cfg mech_ps5 --cfg mech_ps5_payload" \
  cargo build --release -Z build-std=std,panic_abort --target x86_64-unknown-freebsd)
# Some of Rust's calls go through std_gaps.c, threads.c and log.c, which say why.
names=(); for f in stat lstat fstat fstatat readdir pthread_create pthread_join pthread_detach pthread_setname_np write writev; do names+=("--redefine-sym=$f=mech12_$f"); done
llvm-objcopy "${names[@]}" "$here/rust_probe/target/x86_64-unknown-freebsd/release/libps5rust.a" "$work/libps5rust.a"
for c in probe cpu_probe std_gaps threads log; do
  clang -target x86_64-sie-ps5 -isysroot "$sdk" -isystem "$sdk/target/include" -std=c11 -O2 -Wall -Wextra -Werror \
    -fno-stack-protector -fno-plt -femulated-tls -fdenormal-fp-math=ieee -fno-omit-frame-pointer -c "$here/$c.c" -o "$work/$c.o"
done
ld.lld -m elf_x86_64 -pie -T "$sdk/ldscripts/elf_x86_64.x" --eh-frame-hdr -z max-page-size=0x4000 -mllvm -emulated-tls \
  --hash-style=gnu --gc-sections -L "$sdk/target/lib" -o "$out" "$sdk/target/lib/crt1.o" "$work"/{probe,cpu_probe,std_gaps,threads,log}.o \
  "$work/libps5rust.a" \
  --start-group -lc -lunwind -lkernel_web -lSceLibcInternal -lSceNet --end-group
echo "$out"
