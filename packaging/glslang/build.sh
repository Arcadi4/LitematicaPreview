#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || $1 != /* ]]; then
    echo 'Usage: bash build.sh /absolute/output/directory' >&2
    exit 2
fi
version=$(em++ -dumpversion)
if [[ ${version%-git} != 4.0.23 ]]; then
    echo 'Activate emsdk 4.0.23 before building glslang.' >&2
    exit 1
fi

out=$1
recipe=$(cd "$(dirname "$0")" && pwd)
sdk=$(em-config EMSCRIPTEN_ROOT)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

# Cargo.lock: glslang-sys
crate=glslang-sys-0.9.2+e1b562a
sha256=f8ac997482faa54527938d8cc23eeef882d9a68cbce4a9d10bb3d6dbf0d2fbf0
curl -fsSL "https://static.crates.io/crates/glslang-sys/$crate.crate" -o source.crate
printf '%s  source.crate\n' "$sha256" | shasum -a 256 -c -
tar -xzf source.crate "$crate/native"
cd "$crate/native/glslang"

{
    printf '%s: glslang\n\n' "$crate"
    cat LICENSE.txt
    printf '\nglslang file attributions\n\n'
    cat REUSE.toml
    find glslang SPIRV ../build_info StandAlone/DirStackFileIncluder.h -type f \
        -exec sed -En 's@^[/ *]*(Copyright .*)@\1@p' {} + | LC_ALL=C sort -u
    printf '\ngl_types.h\n\n'
    sed -n '1,/^\*\//p' glslang/MachineIndependent/gl_types.h
    printf '\nEmscripten 4.0.23\n\n'
    cat "$sdk/LICENSE"
    printf '\nmusl libc\n\n'
    cat "$sdk/system/lib/libc/musl/COPYRIGHT"
    for lib in libcxx libcxxabi compiler-rt; do
        printf '\nLLVM %s\n\n' "$lib"
        cat "$sdk/system/lib/$lib/LICENSE.TXT"
    done
} > "$work/LICENSE"

em++ -std=c++17 -O3 -DNDEBUG -fno-exceptions \
    -DENABLE_SPIRV=ON -DENABLE_HLSL=ON -DENABLE_OPT=OFF -DENABLE_GLSLANG_BINARIES=OFF \
    -I. -I../build_info \
    glslang/{CInterface,GenericCodeGen,HLSL,MachineIndependent,MachineIndependent/preprocessor,ResourceLimits}/*.cpp \
    SPIRV/*.cpp SPIRV/CInterface/*.cpp "$recipe/compiler.cpp" \
    --no-entry -sENVIRONMENT=worker -sMODULARIZE=1 -sEXPORT_ES6=1 \
    -sSTACK_SIZE=8MB -sSTACK_OVERFLOW_CHECK=1 -sALLOW_MEMORY_GROWTH=1 \
    -sFILESYSTEM=0 -sDYNAMIC_EXECUTION=0 -sINCOMING_MODULE_JS_API=wasmBinary \
    -sEXPORTED_FUNCTIONS=_compile_shader,_free \
    '-sDEFAULT_LIBRARY_FUNCS_TO_INCLUDE=$stringToNewUTF8,$UTF8ToString' \
    --post-js "$recipe/bridge.js" -o "$work/glslang.js"

mkdir -p "$out"
cp "$work"/{glslang.js,glslang.wasm,LICENSE} "$out/"
