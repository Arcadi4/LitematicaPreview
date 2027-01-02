import { crc32 } from "node:zlib";

// Stored ZIP entries keep the fixture in memory and need no platform zip tool.
function zip(files) {
  const entries = Object.entries(files);
  const contents = [];
  const directory = [];
  let offset = 0;
  let directorySize = 0;
  for (const [path, source] of entries) {
    const name = Buffer.from(path);
    const data = Buffer.from(source);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50);
    local.writeUInt16LE(20, 4); // ZIP 2.0, no flags or compression
    local.writeUInt16LE(0x21, 12); // 1980-01-01
    local.writeUInt32LE(crc32(data), 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(name.length, 26);
    contents.push(local, name, data);

    const record = Buffer.alloc(46);
    record.writeUInt32LE(0x02014b50);
    record.writeUInt16LE(20, 4);
    local.copy(record, 6, 4); // Shared fields through extra-field length
    record.writeUInt32LE(offset, 42);
    directory.push(record, name);
    directorySize += record.length + name.length;
    offset += local.length + name.length + data.length;
  }
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directorySize, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...contents, ...directory, end]);
}

export function shaderPack(name, pigment, { auxiliarySize, greenSwitch } = {}) {
  const properties = (auxiliarySize ? `size.buffer.colortex1 = ${auxiliarySize}\n` : "") +
    (greenSwitch ? "profile.Green = GREEN\nprofile.Original = !GREEN\n" : "");
  const buffer = zip({
    ...(properties && { "shaders/shaders.properties": properties }),
    "shaders/gbuffers_terrain.vsh": `#version 120
varying vec2 atlasUV;
void main() {
    atlasUV = gl_MultiTexCoord0.xy;
    gl_Position = ftransform();
}
`,
    "shaders/gbuffers_terrain.fsh": `#version 120
uniform sampler2D texture;
${auxiliarySize ? "uniform sampler2D colortex1;\nconst bool colortex1Clear = false;" : ""}
${greenSwitch ? "//#define GREEN" : ""}
varying vec2 atlasUV;
void main() {
    vec4 block = texture2D(texture, atlasUV);
    float light = 0.45 + dot(block.rgb, vec3(0.15, 0.25, 0.15));
    vec3 ink = ${pigment};
${greenSwitch ? `#ifdef GREEN
    ink = vec3(0.0, 1.0, 0.0);
#endif` : ""}
    ${auxiliarySize ? "ink += texture2D(colortex1, atlasUV).rgb * 0.001;" : ""}
    gl_FragData[0] = vec4(ink * light, block.a);
}
`,
  });
  return { name, mimeType: "application/zip", buffer };
}
