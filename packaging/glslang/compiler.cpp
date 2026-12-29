#include <emscripten/em_js.h>
#include <glslang/Public/resource_limits_c.h>
#include <memory>

EM_JS(void, startup_error, (), {
    shaderResult = new Error('glslang did not start');
});

EM_JS(void, shader_error, (const char* message, const char* log, const char* debug), {
    let detail = UTF8ToString(message);
    if (log) detail += ': Log:\n' + UTF8ToString(log) + '\nDebugLog:\n' + UTF8ToString(debug);
    shaderResult = new Error(detail);
    shaderResult.name = 'ShaderError';
});

EM_JS(void, shader_words, (const unsigned* words, size_t count), {
    const first = words >>> 2;
    shaderResult = HEAPU32.slice(first, first + count);
});

// glslang 0.9.1's DEFAULT_LIMITS differs from the bundled C defaults.
static glslang_resource_t resource_limits() {
    auto limits = *glslang_default_resource();
    limits.max_geometry_uniform_components = 64;
    limits.max_geometry_varying_components = 128;
    limits.max_tess_control_output_components = 16;
    limits.max_tess_control_texture_image_units = 1;
    limits.max_tess_patch_components = 0;
    return limits;
}

extern "C" void compile_shader(unsigned stage, const char* text) {
    static const bool initialized = glslang_initialize_process();
    if (!initialized) {
        return startup_error();
    }

    static const auto limits = resource_limits();
    constexpr glslang_stage_t stages[] = {
        GLSLANG_STAGE_VERTEX, GLSLANG_STAGE_FRAGMENT, GLSLANG_STAGE_COMPUTE,
    };
    glslang_input_t input{};
    input.language = GLSLANG_SOURCE_GLSL;
    input.stage = stages[stage];
    input.client = GLSLANG_CLIENT_VULKAN;
    input.client_version = GLSLANG_TARGET_VULKAN_1_1;
    input.target_language = GLSLANG_TARGET_SPV;
    input.target_language_version = GLSLANG_TARGET_SPV_1_3;
    input.code = text;
    input.default_version = 100;
    input.default_profile = GLSLANG_NO_PROFILE;
    input.messages = GLSLANG_MSG_DEFAULT_BIT;
    input.resource = &limits;

    std::unique_ptr<glslang_shader_t, decltype(&glslang_shader_delete)> shader(
        glslang_shader_create(&input), glslang_shader_delete);
    if (!glslang_shader_preprocess(shader.get(), &input) || !glslang_shader_parse(shader.get(), &input)) {
        return shader_error("parse error", glslang_shader_get_info_log(shader.get()),
                            glslang_shader_get_info_debug_log(shader.get()));
    }

    std::unique_ptr<glslang_program_t, decltype(&glslang_program_delete)> program(
        glslang_program_create(), glslang_program_delete);
    glslang_program_add_shader(program.get(), shader.get());
    if (!glslang_program_link(program.get(), GLSLANG_MSG_VULKAN_RULES_BIT | GLSLANG_MSG_SPV_RULES_BIT)) {
        return shader_error("program link error", glslang_program_get_info_log(program.get()),
                            glslang_program_get_info_debug_log(program.get()));
    }

    glslang_program_SPIRV_generate(program.get(), input.stage);
    const auto count = glslang_program_SPIRV_get_size(program.get());
    if (!count) {
        const char* error = glslang_program_SPIRV_get_messages(program.get());
        return shader_error(error ? error : "glslang produced no SPIR-V", nullptr, nullptr);
    }
    shader_words(glslang_program_SPIRV_get_ptr(program.get()), count);
}
