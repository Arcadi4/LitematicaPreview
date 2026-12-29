// Throw only after glslang's program and shader have been destroyed.
let shaderResult;
Module['compile'] = (stage, text) => {
    if (stage !== 0 && stage !== 1 && stage !== 2) {
        throw new RangeError('Unknown shader stage');
    }
    if (typeof text !== 'string' || text.includes('\0')) {
        throw new TypeError('Expected GLSL text without NUL bytes');
    }
    const source = stringToNewUTF8(text);
    if (!source) throw new Error('Cannot allocate GLSL source');
    try {
        _compile_shader(stage, source);
        if (shaderResult instanceof Error) throw shaderResult;
        return shaderResult;
    } finally {
        shaderResult = undefined;
        _free(source);
    }
};
