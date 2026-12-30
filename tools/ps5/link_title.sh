#!/usr/bin/env bash
# link_title.sh VULKAN SDK RUST TITLE OUT: links a title for the PS5 and packs its folder. Runs on Linux, or in Ubuntu below Windows.
# VULKAN is a checkout of PS5_Vulkan (tried with 7f492b4c) after its tools/setup-native-dependencies.sh, tools/build-radv.sh release and
# tools/rebuild-libc.sh. SDK is the kit that ps5/tools/setup-sdk.sh of PS5_VulkanTemplate (tried with 91179df7) installs.
# RUST is the title's static library, TITLE the folder with its param.json and icon0.png, OUT the folder to make <title ID>/ in.
# The result holds parts of PS5_Vulkan and PS5_PayloadSDK, which are under GPL-3.0-or-later, and Mesa.
set -euo pipefail
[ $# = 5 ] || { sed -n 2,6p "$0"; exit 2; }
vulkan=$(realpath "$1"); sdk=$(realpath "$2"); rust=$(realpath "$3"); title=$(realpath "$4"); out=$(realpath -m "$5"); here=$(realpath "$(dirname "$0")")
radv=$vulkan/.deps/native/radv-release
tool=$vulkan/build/runtime-shim/ps5-native-tool; native=$vulkan/tooling/native
for f in "$radv/lib/libvulkan_radeon.ps5.a" "$tool" "$vulkan/runtime/libc.prx" "$sdk/bin/prospero-lld"; do
  [ -e "$f" ] || { echo "missing: $f" >&2; exit 2; }
done
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
cc() { PS5_PAYLOAD_SDK="$sdk" sh "$vulkan/tooling/prospero-clang18" "$@"; }

cc -std=c++20 -O2 -fno-exceptions -fno-rtti -c "$native/app_crt.cpp" -o "$work/app_crt.o"
for c in std_gaps threads log; do cc -std=c11 -O2 -Wall -Wextra -Werror -fPIC -c "$here/$c.c" -o "$work/$c.o"; done
# Some of Rust's calls go through std_gaps.c, threads.c and log.c, which say why.
names=(); for f in stat lstat fstat fstatat readdir pthread_create pthread_join pthread_detach pthread_setname_np write writev gai_strerror; do names+=("--redefine-sym=$f=mech12_$f"); done
llvm-objcopy "${names[@]}" "$rust" "$work/rust.a"
# Only what `main` reaches: the rest of Rust's library asks for functions that the console lacks. The driver has to stay whole, so this is
# not left to the last link.
"$sdk/bin/ld.lld" -m elf_x86_64 -r --gc-sections -e main -u main -o "$work/rust.o" "$work/rust.a"
# The driver calls a library that the SDK has no stub for.
for l in libSceAgc:agc_canary_link_stub libSceAgcDriver:agc_driver_canary_link_stub; do
  cc -std=c11 -O2 -fPIC -c "$vulkan/vendor/ps5/sdk/stubs/${l#*:}.c" -o "$work/stub.o"
  "$sdk/bin/prospero-lld" --shared -soname "${l%:*}.prx" -o "$work/${l%:*}.so" "$work/stub.o"
done
stubs=("$work/libSceAgc.so" "$work/libSceAgcDriver.so")

# shellcheck source=/dev/null
source "$vulkan/tools/radv-link.sh"
radv_link_recipe "$vulkan" "$sdk" "$radv/lib/libvulkan_radeon.ps5.a"
# Nothing of the program may be seen from outside, or the console's converter refuses it.
# --no-dynamic-linker leaves out what the driver only names as optional, which the converter would look for.
"$sdk/bin/prospero-lld" "${radv_linker_script[@]}" --eh-frame-hdr --no-dynamic-linker "${radv_link_flags[@]}" \
  --version-script "$native/app-symbols.map" --exclude-libs=ALL -e _start -o "$work/title.elf" \
  "$work/app_crt.o" "$work/std_gaps.o" "$work/threads.o" "$work/log.o" "$work/rust.o" "${stubs[@]}" "${radv_link_inputs[@]}" --as-needed "$sdk"/target/lib/*.so
# What only these two libraries offer is missing in a title, and calling it would jump to address 0.
missing=$(comm -23 \
  <("$sdk/bin/llvm-nm" -D --undefined-only "$work/title.elf" | awk '$1 == "U" { sub(/@.*/, "", $2); print $2 }' | sort -u) \
  <(for l in "$sdk"/target/lib/*.so "${stubs[@]}"; do
      case ${l##*/} in libkernel_sys.so | libScePosixForWebKit.so) continue ;; esac
      "$sdk/bin/llvm-nm" -D --defined-only "$l" 2>/dev/null | awk '{ print $NF }'
    done | sort -u))
[ -z "$missing" ] || { echo "not on the console: ${missing//$'\n'/ }" >&2; exit 1; }

shown=$("$sdk/bin/llvm-nm" -D --defined-only "$work/title.elf" | awk '$NF != "_start" { print $NF }')
[ -z "$shown" ] || { echo "seen from outside: ${shown//$'\n'/ }" >&2; exit 1; }

"$tool" link --in "$work/title.elf" --out "$work/eboot.elf" --stub-dir "$sdk/target/lib" --stub "${stubs[0]}" --stub "${stubs[1]}" \
  --module-sdk 0x02000009 --companion-sdk 0x08050001 --file-name eboot.elf
id=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["titleId"])' "$title/param.json")
mkdir -p "$out/$id/sce_sys" "$out/$id/sce_module"
"$tool" self --sign --in "$work/eboot.elf" --out "$out/$id/eboot.bin" --magic 0x1D3D154F
"$tool" self --inspect --file "$out/$id/eboot.bin" >/dev/null
cp "$title/param.json" "$title/icon0.png" "$out/$id/sce_sys/"
# Background and music, if presentation.py made them.
for f in pic0.dds pic1.dds pic1.png snd0.at9; do
  rm -f "$out/$id/sce_sys/$f"
  if [ -e "$title/$f" ]; then cp "$title/$f" "$out/$id/sce_sys/"; fi
done
cp "$vulkan/runtime/libc.prx" "$out/$id/sce_module/"

# What the archive has to say about the parts that are not Rust; tools/package.py adds it to the rest.
top=$(dirname "$vulkan"); mesa=$(sed -n 's/^revision: //p' "$radv/PROVENANCE.txt")
kit=$(cat "$sdk/.ps5-sdk-revision"); own=$(git -C "$vulkan" rev-parse HEAD)
part() { printf '%s\n\n' "$1"; shift; "$@"; printf '\n\n%0100d\n\n' 0 | tr 0 =; }
{
  part "PS5_PayloadSDK, its platform layer and headers: GPL-3.0-or-later, https://github.com/mihawk-99/PS5_PayloadSDK at $kit" \
    git -C "$top/PS5_PayloadSDK" show "$kit:LICENSE"
  part "In it, the regular expressions of musl: MIT" git -C "$top/PS5_PayloadSDK" show "$kit:platform/src/regex/COPYRIGHT.musl"
  part "In it, dlmalloc: public domain" git -C "$top/PS5_PayloadSDK" show "$kit:platform/src/dlmalloc/SOURCE"
  part "PS5_Vulkan, start code, link recipe and libc.prx: GPL-3.0-or-later, https://github.com/mihawk-99/PS5_Vulkan at $own. The same text as above." true
  part "RADV of Mesa: MIT and others for each file, https://github.com/mihawk-99/PS5_Mesa at $mesa" \
    git -C "$top/PS5_Mesa" show "$mesa:docs/license.rst"
  for f in $(git -C "$top/PS5_Mesa" ls-tree -r --name-only "$mesa" licenses/); do
    part "A licence that parts of Mesa name: ${f#licenses/}" git -C "$top/PS5_Mesa" show "$mesa:$f"
  done
  part "libc++, libc++abi, libunwind and compiler-rt of LLVM: Apache-2.0 WITH LLVM-exception" cat /usr/share/doc/llvm-18/copyright
} > "$out/$id-native-notices.txt"
echo "$out/$id"; ls -la "$out/$id"
