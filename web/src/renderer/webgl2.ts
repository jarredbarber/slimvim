import type { SlimVimEditor } from '../wasm-pkg/slimvim_wasm';

const QUAD_VS = `#version 300 es
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec4 a_rect;
layout(location = 2) in vec4 a_color;

uniform vec2 u_resolution;
out vec4 v_color;

void main() {
  vec2 px = a_rect.xy + a_pos * a_rect.zw;
  vec2 clip = (px / u_resolution) * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
  v_color = a_color;
}
`;

const QUAD_FS = `#version 300 es
precision mediump float;
uniform float u_alpha_scale;
in vec4 v_color;
out vec4 outColor;

void main() {
  outColor = vec4(v_color.rgb, v_color.a * u_alpha_scale);
}
`;

const GLYPH_VS = `#version 300 es
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec4 a_rect;
layout(location = 2) in vec4 a_uv;
layout(location = 3) in vec4 a_color;

uniform vec2 u_resolution;
out vec2 v_uv;
out vec4 v_color;

void main() {
  vec2 px = a_rect.xy + a_pos * a_rect.zw;
  vec2 clip = (px / u_resolution) * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
  v_uv = mix(a_uv.xy, a_uv.zw, a_pos);
  v_color = a_color;
}
`;

const GLYPH_FS = `#version 300 es
precision mediump float;
uniform sampler2D u_atlas;
in vec2 v_uv;
in vec4 v_color;
out vec4 outColor;

void main() {
  float alpha = texture(u_atlas, v_uv).r;
  outColor = vec4(v_color.rgb, v_color.a * alpha);
}
`;

const PRIMITIVE_VS = `#version 300 es
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec4 a_rect;
layout(location = 2) in vec4 a_color;
layout(location = 3) in vec4 a_meta;

uniform vec2 u_resolution;
out vec2 v_local;
out vec2 v_size;
out vec4 v_color;
out vec4 v_meta;

void main() {
  vec2 px = a_rect.xy + a_pos * a_rect.zw;
  vec2 clip = (px / u_resolution) * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
  v_local = a_pos;
  v_size = a_rect.zw;
  v_color = a_color;
  v_meta = a_meta;
}
`;

const PRIMITIVE_FS = `#version 300 es
precision highp float;
in vec2 v_local;
in vec2 v_size;
in vec4 v_color;
in vec4 v_meta;
out vec4 outColor;

void main() {
  int kind = int(v_meta.x + 0.5);
  float alpha = 1.0;

  if (kind == 1) {
    vec2 cell = mod(floor(gl_FragCoord.xy), 2.0);
    if (v_meta.y < 0.35) {
      alpha = (cell.x < 0.5 && cell.y < 0.5) ? 1.0 : 0.0;
    } else if (v_meta.y < 0.65) {
      alpha = (abs(cell.x - cell.y) < 0.5) ? 1.0 : 0.0;
    } else {
      alpha = (cell.x < 0.5 && cell.y < 0.5) ? 0.0 : 1.0;
    }
  } else if (kind == 2) {
    vec2 p = v_local * v_size;
    float half_t = max(0.5, v_meta.z * 0.5);
    vec2 a = v_meta.y < 0.5 ? vec2(0.0, v_size.y) : vec2(0.0, 0.0);
    vec2 b = v_meta.y < 0.5 ? vec2(v_size.x, 0.0) : v_size;
    vec2 ab = b - a;
    float t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-5), 0.0, 1.0);
    float dist = length(p - (a + ab * t));
    alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
  } else if (kind == 3) {
    int corner = int(v_meta.y + 0.5);
    vec2 p = v_local * v_size;
    float half_t = max(0.5, v_meta.z * 0.5);
    bool flip_x = (corner == 1 || corner == 2);
    bool flip_y = (corner == 2 || corner == 3);
    vec2 q = vec2(flip_x ? (v_size.x - p.x) : p.x, flip_y ? (v_size.y - p.y) : p.y);
    vec2 mid = v_size * 0.5;
    float r = min(mid.x, mid.y);
    vec2 c = mid + vec2(r);
    float dist;
    if (q.x <= c.x && q.y <= c.y) {
      dist = abs(length(q - c) - r);
    } else {
      float d_h = (q.x >= c.x && q.x <= v_size.x) ? abs(q.y - mid.y) : length(q - vec2(c.x, mid.y));
      float d_v = (q.y >= c.y && q.y <= v_size.y) ? abs(q.x - mid.x) : length(q - vec2(mid.x, c.y));
      dist = min(d_h, d_v);
    }
    alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
  } else if (kind == 4) {
    vec2 p = v_local * v_size;
    float period = max(v_meta.y, 2.0);
    float half_t = max(0.5, v_meta.z * 0.5);
    float amp = max(0.5, v_size.y * 0.5 - half_t - 0.5);
    float freq = 6.2831853 / period;
    float phase = (p.x + v_meta.w) * freq;
    float wave_y = v_size.y * 0.5 + amp * sin(phase);
    float slope = amp * freq * cos(phase);
    float dist = abs(p.y - wave_y) / sqrt(1.0 + slope * slope);
    alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
  } else if (kind == 5) {
    vec2 p = v_local * v_size;
    float pitch = max(v_meta.y, 2.0);
    float radius = max(0.6, v_meta.z);
    float cell_x = mod(p.x + v_meta.w, pitch) - pitch * 0.5;
    float dist = length(vec2(cell_x, p.y - v_size.y * 0.5));
    alpha = 1.0 - smoothstep(radius - 0.5, radius + 0.5, dist);
  } else if (kind == 6) {
    vec2 p = v_local * v_size;
    float pitch = max(v_meta.y, 2.0);
    float dash_w = pitch * v_meta.z;
    float local_x = mod(p.x + v_meta.w, pitch);
    float dist = max(local_x - dash_w, -local_x);
    alpha = 1.0 - smoothstep(-0.5, 0.5, dist);
  } else if (kind == 7) {
    vec2 half_size = v_size * 0.5;
    vec2 p = abs(v_local * v_size - half_size);
    float half_t = max(0.5, v_meta.z * 0.5);
    float r = clamp(v_meta.y, half_t, min(half_size.x, half_size.y));
    vec2 q = p - (half_size - vec2(r));
    float sdf = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
    float dist = abs(sdf + half_t);
    alpha = 1.0 - smoothstep(half_t - 0.55, half_t + 0.55, dist);
  }

  if (alpha <= 0.0) {
    discard;
  }
  outColor = vec4(v_color.rgb, v_color.a * alpha);
}
`;

const FULLSCREEN_VS = `#version 300 es
layout(location = 0) in vec2 a_pos;
out vec2 v_uv;

void main() {
  vec2 clip = a_pos * 2.0 - 1.0;
  gl_Position = vec4(clip.x, clip.y, 0.0, 1.0);
  v_uv = a_pos;
}
`;

const BLUR_FS = `#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_texel_dir;
in vec2 v_uv;
out vec4 outColor;

void main() {
  vec4 sum = texture(u_tex, v_uv) * 0.227027;
  sum += texture(u_tex, v_uv + u_texel_dir * 1.384615) * 0.316216;
  sum += texture(u_tex, v_uv - u_texel_dir * 1.384615) * 0.316216;
  sum += texture(u_tex, v_uv + u_texel_dir * 3.230769) * 0.070270;
  sum += texture(u_tex, v_uv - u_texel_dir * 3.230769) * 0.070270;
  outColor = vec4(sum.rgb, 1.0);
}
`;

const BLIT_FS = `#version 300 es
precision mediump float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 outColor;

void main() {
  outColor = vec4(texture(u_tex, v_uv).rgb, 1.0);
}
`;

export const MIN_DPR = 0.25;

export function normalizeDpr(rawDpr: number): number {
  return Number.isFinite(rawDpr) && rawDpr > 0 ? Math.max(MIN_DPR, rawDpr) : 1;
}

export interface CanvasMetrics {
  cols: number;
  rows: number;
  widthPx: number;
  heightPx: number;
  dpr: number;
}

export interface PreparedFrameViews {
  bgAll: Float32Array;
  glyphAll: Float32Array;
  primitiveAll: Float32Array;
  overlayAll: Float32Array;
}

export interface WebGL2ViewOptions {
  backdropBlur?: boolean;
  floatingOpacity?: number;
}

const DEFAULT_FLOATING_OPACITY = 0.90;
const LAYER_KIND_OVERLAY = 3;

function createRgbaTexture(
  gl: WebGL2RenderingContext,
  width: number,
  height: number,
): WebGLTexture | null {
  const tex = gl.createTexture();
  if (!tex) return null;
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
  return tex;
}

function createFramebufferWithTexture(
  gl: WebGL2RenderingContext,
  width: number,
  height: number,
): { fbo: WebGLFramebuffer; tex: WebGLTexture } | null {
  const tex = createRgbaTexture(gl, width, height);
  const fbo = gl.createFramebuffer();
  if (!tex || !fbo) {
    if (tex) gl.deleteTexture(tex);
    if (fbo) gl.deleteFramebuffer(fbo);
    return null;
  }
  gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
  gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  return { fbo, tex };
}

function compileShader(gl: WebGL2RenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) {
    throw new Error('Failed to create WebGL shader');
  }
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader) ?? 'Unknown shader compile error';
    gl.deleteShader(shader);
    throw new Error(info);
  }
  return shader;
}

function createProgram(
  gl: WebGL2RenderingContext,
  vsSource: string,
  fsSource: string,
): WebGLProgram {
  const vs = compileShader(gl, gl.VERTEX_SHADER, vsSource);
  const fs = compileShader(gl, gl.FRAGMENT_SHADER, fsSource);
  const program = gl.createProgram();
  if (!program) {
    throw new Error('Failed to create WebGL program');
  }
  gl.attachShader(program, vs);
  gl.attachShader(program, fs);
  gl.linkProgram(program);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const info = gl.getProgramInfoLog(program) ?? 'Unknown link error';
    gl.deleteProgram(program);
    throw new Error(info);
  }
  return program;
}

function createInstancedQuadVao(
  gl: WebGL2RenderingContext,
  unitQuadVbo: WebGLBuffer,
  instanceVbo: WebGLBuffer,
  vec4AttrCount: number,
): WebGLVertexArrayObject {
  const vao = gl.createVertexArray();
  if (!vao) {
    throw new Error('Failed to create WebGL VAO');
  }
  gl.bindVertexArray(vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, unitQuadVbo);
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

  const strideBytes = vec4AttrCount * 16;
  gl.bindBuffer(gl.ARRAY_BUFFER, instanceVbo);
  for (let i = 0; i < vec4AttrCount; i += 1) {
    const loc = i + 1;
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 4, gl.FLOAT, false, strideBytes, i * 16);
    gl.vertexAttribDivisor(loc, 1);
  }
  return vao;
}

export class WebGL2View {
  private readonly canvas: HTMLCanvasElement;
  private readonly gl: WebGL2RenderingContext;
  private readonly memory: WebAssembly.Memory;

  private readonly quadProgram: WebGLProgram;
  private readonly quadResolutionLoc: WebGLUniformLocation | null;
  private readonly quadAlphaScaleLoc: WebGLUniformLocation | null;
  private readonly quadVao: WebGLVertexArrayObject;
  private readonly quadInstanceVbo: WebGLBuffer;
  private quadVboCapacityBytes = 0;

  private readonly glyphProgram: WebGLProgram;
  private readonly glyphResolutionLoc: WebGLUniformLocation | null;
  private readonly glyphAtlasLoc: WebGLUniformLocation | null;
  private readonly glyphVao: WebGLVertexArrayObject;
  private readonly glyphInstanceVbo: WebGLBuffer;
  private glyphVboCapacityBytes = 0;

  private readonly primitiveProgram: WebGLProgram;
  private readonly primitiveResolutionLoc: WebGLUniformLocation | null;
  private readonly primitiveVao: WebGLVertexArrayObject;
  private readonly primitiveInstanceVbo: WebGLBuffer;
  private primitiveVboCapacityBytes = 0;

  private readonly blurProgram: WebGLProgram;
  private readonly blurTexLoc: WebGLUniformLocation | null;
  private readonly blurTexelDirLoc: WebGLUniformLocation | null;

  private readonly blitProgram: WebGLProgram;
  private readonly blitTexLoc: WebGLUniformLocation | null;

  private readonly screenQuadVao: WebGLVertexArrayObject;
  private readonly unitQuadVbo: WebGLBuffer;
  private readonly atlasTexture: WebGLTexture;
  private atlasTexWidth = 0;
  private atlasTexHeight = 0;
  private disposed = false;
  private readonly emptyFloat32 = new Float32Array(0);
  private readonly shadowQuadScratch = new Float32Array(3 * 8);

  private backdropBlurExplicit: boolean | undefined;
  private reducedTransparencyMql: MediaQueryList | null = null;
  private reducedMotionMql: MediaQueryList | null = null;
  private reducedPrefMatched = false;
  private readonly onReducedPrefChange = (): void => {
    this.reducedPrefMatched = Boolean(
      this.reducedTransparencyMql?.matches || this.reducedMotionMql?.matches,
    );
  };
  private floatingOpacity: number;
  private currentDpr = 1;

  private fboWidth = 0;
  private fboHeight = 0;
  private blurWidth = 0;
  private blurHeight = 0;
  private sceneFbo: WebGLFramebuffer | null = null;
  private sceneTex: WebGLTexture | null = null;
  private blurTempFbo: WebGLFramebuffer | null = null;
  private blurTempTex: WebGLTexture | null = null;
  private blurOutFbo: WebGLFramebuffer | null = null;
  private blurOutTex: WebGLTexture | null = null;

  constructor(
    canvas: HTMLCanvasElement,
    memory: WebAssembly.Memory,
    options: WebGL2ViewOptions = {},
  ) {
    this.canvas = canvas;
    this.memory = memory;
    this.backdropBlurExplicit = options.backdropBlur;
    const rawOpacity = options.floatingOpacity ?? DEFAULT_FLOATING_OPACITY;
    this.floatingOpacity = Number.isFinite(rawOpacity)
      ? Math.min(1, Math.max(0, rawOpacity))
      : DEFAULT_FLOATING_OPACITY;

    const gl = canvas.getContext('webgl2', {
      alpha: false,
      antialias: false,
      preserveDrawingBuffer: true,
    });
    if (!gl) {
      throw new Error('WebGL2 context unavailable');
    }
    this.gl = gl;

    this.quadProgram = createProgram(gl, QUAD_VS, QUAD_FS);
    this.quadResolutionLoc = gl.getUniformLocation(this.quadProgram, 'u_resolution');
    this.quadAlphaScaleLoc = gl.getUniformLocation(this.quadProgram, 'u_alpha_scale');

    this.glyphProgram = createProgram(gl, GLYPH_VS, GLYPH_FS);
    this.glyphResolutionLoc = gl.getUniformLocation(this.glyphProgram, 'u_resolution');
    this.glyphAtlasLoc = gl.getUniformLocation(this.glyphProgram, 'u_atlas');

    this.primitiveProgram = createProgram(gl, PRIMITIVE_VS, PRIMITIVE_FS);
    this.primitiveResolutionLoc = gl.getUniformLocation(this.primitiveProgram, 'u_resolution');

    this.blurProgram = createProgram(gl, FULLSCREEN_VS, BLUR_FS);
    this.blurTexLoc = gl.getUniformLocation(this.blurProgram, 'u_tex');
    this.blurTexelDirLoc = gl.getUniformLocation(this.blurProgram, 'u_texel_dir');

    this.blitProgram = createProgram(gl, FULLSCREEN_VS, BLIT_FS);
    this.blitTexLoc = gl.getUniformLocation(this.blitProgram, 'u_tex');

    const unitQuad = new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]);
    const unitVbo = gl.createBuffer();
    const screenVao = gl.createVertexArray();
    const quadVbo = gl.createBuffer();
    const glyphVbo = gl.createBuffer();
    const primVbo = gl.createBuffer();
    const atlasTex = gl.createTexture();
    if (!unitVbo || !screenVao || !quadVbo || !glyphVbo || !primVbo || !atlasTex) {
      throw new Error('Failed to allocate WebGL2 buffers/textures');
    }

    this.unitQuadVbo = unitVbo;
    gl.bindBuffer(gl.ARRAY_BUFFER, this.unitQuadVbo);
    gl.bufferData(gl.ARRAY_BUFFER, unitQuad, gl.STATIC_DRAW);

    this.screenQuadVao = screenVao;
    gl.bindVertexArray(this.screenQuadVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.unitQuadVbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    this.quadInstanceVbo = quadVbo;
    this.quadVao = createInstancedQuadVao(gl, this.unitQuadVbo, this.quadInstanceVbo, 2);

    this.glyphInstanceVbo = glyphVbo;
    this.glyphVao = createInstancedQuadVao(gl, this.unitQuadVbo, this.glyphInstanceVbo, 3);

    this.primitiveInstanceVbo = primVbo;
    this.primitiveVao = createInstancedQuadVao(
      gl,
      this.unitQuadVbo,
      this.primitiveInstanceVbo,
      3,
    );

    gl.bindVertexArray(null);

    this.atlasTexture = atlasTex;
    gl.bindTexture(gl.TEXTURE_2D, this.atlasTexture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);

    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);

    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      this.reducedTransparencyMql = window.matchMedia('(prefers-reduced-transparency: reduce)');
      this.reducedMotionMql = window.matchMedia('(prefers-reduced-motion: reduce)');
      this.onReducedPrefChange();
      this.reducedTransparencyMql?.addEventListener?.('change', this.onReducedPrefChange);
      this.reducedMotionMql?.addEventListener?.('change', this.onReducedPrefChange);
    }
  }

  setFloatingOpacity(opacity: number): void {
    this.floatingOpacity = Number.isFinite(opacity)
      ? Math.min(1, Math.max(0, opacity))
      : DEFAULT_FLOATING_OPACITY;
  }

  getFloatingOpacity(): number {
    return this.floatingOpacity;
  }

  setBackdropBlur(enabled: boolean): void {
    this.backdropBlurExplicit = enabled;
  }

  isBackdropBlurEnabled(): boolean {
    if (this.backdropBlurExplicit !== undefined) {
      return this.backdropBlurExplicit;
    }
    return !this.reducedPrefMatched;
  }

  measureAndResizeCanvas(
    editor: SlimVimEditor,
    fontSizeCss: number,
    lineHeight: number,
  ): CanvasMetrics {
    const dpr = normalizeDpr(window.devicePixelRatio);
    this.currentDpr = dpr;
    const rect = this.canvas.getBoundingClientRect();
    const widthPx = Math.max(1, Math.floor(rect.width * dpr));
    const heightPx = Math.max(1, Math.floor(rect.height * dpr));

    if (this.canvas.width !== widthPx || this.canvas.height !== heightPx) {
      this.canvas.width = widthPx;
      this.canvas.height = heightPx;
    }

    editor.set_metrics(fontSizeCss, lineHeight, dpr);
    editor.resize(widthPx, heightPx);

    return {
      cols: editor.cols(),
      rows: editor.rows(),
      widthPx,
      heightPx,
      dpr,
    };
  }

  private ensureBlurTargets(w: number, h: number): boolean {
    const gl = this.gl;
    const bw = Math.max(1, Math.floor(w / 2));
    const bh = Math.max(1, Math.floor(h / 2));
    if (this.fboWidth === w && this.fboHeight === h && this.sceneFbo) {
      return true;
    }
    this.disposeBlurTargets();

    const scene = createFramebufferWithTexture(gl, w, h);
    const temp = createFramebufferWithTexture(gl, bw, bh);
    const out = createFramebufferWithTexture(gl, bw, bh);
    if (!scene || !temp || !out) {
      if (scene) {
        gl.deleteFramebuffer(scene.fbo);
        gl.deleteTexture(scene.tex);
      }
      if (temp) {
        gl.deleteFramebuffer(temp.fbo);
        gl.deleteTexture(temp.tex);
      }
      if (out) {
        gl.deleteFramebuffer(out.fbo);
        gl.deleteTexture(out.tex);
      }
      return false;
    }
    this.sceneFbo = scene.fbo;
    this.sceneTex = scene.tex;
    this.blurTempFbo = temp.fbo;
    this.blurTempTex = temp.tex;
    this.blurOutFbo = out.fbo;
    this.blurOutTex = out.tex;
    this.fboWidth = w;
    this.fboHeight = h;
    this.blurWidth = bw;
    this.blurHeight = bh;
    return true;
  }

  private disposeBlurTargets(): void {
    const gl = this.gl;
    if (this.sceneFbo) gl.deleteFramebuffer(this.sceneFbo);
    if (this.sceneTex) gl.deleteTexture(this.sceneTex);
    if (this.blurTempFbo) gl.deleteFramebuffer(this.blurTempFbo);
    if (this.blurTempTex) gl.deleteTexture(this.blurTempTex);
    if (this.blurOutFbo) gl.deleteFramebuffer(this.blurOutFbo);
    if (this.blurOutTex) gl.deleteTexture(this.blurOutTex);
    this.sceneFbo = null;
    this.sceneTex = null;
    this.blurTempFbo = null;
    this.blurTempTex = null;
    this.blurOutFbo = null;
    this.blurOutTex = null;
    this.fboWidth = 0;
    this.fboHeight = 0;
    this.blurWidth = 0;
    this.blurHeight = 0;
  }

  private setBlurScissorTopLeft(
    x: number,
    y: number,
    rw: number,
    rh: number,
    fullW: number,
    fullH: number,
    padXFull: number,
    padYFull: number,
  ): boolean {
    const bw = this.blurWidth;
    const bh = this.blurHeight;
    if (bw <= 0 || bh <= 0 || fullW <= 0 || fullH <= 0) return false;
    const scaleX = bw / fullW;
    const scaleY = bh / fullH;
    const x0 = Math.max(0, Math.floor((x - padXFull) * scaleX) - 1);
    const x1 = Math.min(bw, Math.ceil((x + rw + padXFull) * scaleX) + 1);
    const yTop0 = Math.max(0, Math.floor((y - padYFull) * scaleY) - 1);
    const yTop1 = Math.min(bh, Math.ceil((y + rh + padYFull) * scaleY) + 1);
    const sw = Math.max(0, x1 - x0);
    const sh = Math.max(0, yTop1 - yTop0);
    if (sw === 0 || sh === 0) return false;
    const sy = Math.max(0, bh - yTop1);
    this.gl.enable(this.gl.SCISSOR_TEST);
    this.gl.scissor(x0, sy, sw, sh);
    return true;
  }

  private blurSceneToOut(
    w: number,
    h: number,
    clipX: number,
    clipY: number,
    clipW: number,
    clipH: number,
  ): void {
    const gl = this.gl;
    if (
      !this.sceneFbo ||
      !this.sceneTex ||
      !this.blurTempFbo ||
      !this.blurTempTex ||
      !this.blurOutFbo
    ) {
      return;
    }
    gl.disable(gl.BLEND);
    gl.bindVertexArray(this.screenQuadVao);
    gl.useProgram(this.blurProgram);
    gl.uniform1i(this.blurTexLoc, 0);

    const blurRadiusPx = 1.5 * normalizeDpr(this.currentDpr);
    const safeW = Math.max(1, w);
    const safeH = Math.max(1, h);
    const padVertFull = Math.ceil(blurRadiusPx * 3.5) + 10;
    const padOutFull = 4;

    gl.bindFramebuffer(gl.FRAMEBUFFER, this.blurTempFbo);
    gl.viewport(0, 0, this.blurWidth, this.blurHeight);
    if (this.setBlurScissorTopLeft(clipX, clipY, clipW, clipH, safeW, safeH, padOutFull, padVertFull)) {
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this.sceneTex);
      gl.uniform2f(this.blurTexelDirLoc, blurRadiusPx / safeW, 0.0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, this.blurOutFbo);
    if (this.setBlurScissorTopLeft(clipX, clipY, clipW, clipH, safeW, safeH, padOutFull, padOutFull)) {
      gl.bindTexture(gl.TEXTURE_2D, this.blurTempTex);
      gl.uniform2f(this.blurTexelDirLoc, 0.0, blurRadiusPx / safeH);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, this.sceneFbo);
    gl.viewport(0, 0, w, h);
    gl.disable(gl.SCISSOR_TEST);
    gl.enable(gl.BLEND);
  }

  private drawFullscreenBlit(tex: WebGLTexture): void {
    const gl = this.gl;
    gl.useProgram(this.blitProgram);
    gl.uniform1i(this.blitTexLoc, 0);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.bindVertexArray(this.screenQuadVao);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }

  private blitSceneToScreen(w: number, h: number): void {
    const gl = this.gl;
    if (!this.sceneTex) return;
    gl.disable(gl.SCISSOR_TEST);
    gl.disable(gl.BLEND);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, w, h);
    this.drawFullscreenBlit(this.sceneTex);
    gl.enable(gl.BLEND);
  }

  private drawBlurredBackdropInRect(
    x: number,
    y: number,
    bw: number,
    bh: number,
    w: number,
    h: number,
  ): void {
    if (!this.blurOutTex) return;
    this.setScissorTopLeft(x, y, bw, bh, w, h);
    this.drawFullscreenBlit(this.blurOutTex);
  }

  private drawFloatElevationShadow(
    cx: number,
    cy: number,
    cw: number,
    ch: number,
    w: number,
    h: number,
  ): void {
    const dpr = normalizeDpr(this.currentDpr);
    const q = this.shadowQuadScratch;
    const steps: Array<[number, number, number, number, number]> = [
      [-8 * dpr, -3 * dpr, 16 * dpr, 18 * dpr, 0.12],
      [-4 * dpr, -1 * dpr, 8 * dpr, 10 * dpr, 0.18],
      [-1 * dpr, 1 * dpr, 2 * dpr, 4 * dpr, 0.24],
    ];
    for (let i = 0; i < steps.length; i += 1) {
      const [dx, dy, dw, dh, a] = steps[i];
      const off = i * 8;
      q[off] = cx + dx;
      q[off + 1] = cy + dy;
      q[off + 2] = Math.max(0, cw + dw);
      q[off + 3] = Math.max(0, ch + dh);
      q[off + 4] = 0;
      q[off + 5] = 0;
      q[off + 6] = 0;
      q[off + 7] = a;
    }
    this.gl.disable(this.gl.SCISSOR_TEST);
    this.quadVboCapacityBytes = this.drawInstancedPass(
      this.quadProgram,
      this.quadResolutionLoc,
      this.quadVao,
      this.quadInstanceVbo,
      this.quadVboCapacityBytes,
      q,
      w,
      h,
      steps.length,
      (ctx) => {
        ctx.uniform1f(this.quadAlphaScaleLoc, 1.0);
      },
    );
  }

  private wasmFloatSlice(ptr: number, len: number): Float32Array {
    return len > 0 ? new Float32Array(this.memory.buffer, ptr, len) : this.emptyFloat32;
  }

  private uploadAtlasIfDirty(editor: SlimVimEditor): void {
    if (!editor.atlas_dirty()) return;
    const gl = this.gl;
    const w = editor.atlas_width();
    const h = editor.atlas_height();
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.atlasTexture);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);

    const needsFull =
      this.atlasTexWidth !== w ||
      this.atlasTexHeight !== h ||
      editor.atlas_needs_full_upload();

    if (needsFull) {
      const atlasBytes = new Uint8Array(this.memory.buffer, editor.atlas_ptr(), editor.atlas_len());
      gl.texImage2D(
        gl.TEXTURE_2D,
        0,
        gl.R8,
        w,
        h,
        0,
        gl.RED,
        gl.UNSIGNED_BYTE,
        atlasBytes,
      );
      this.atlasTexWidth = w;
      this.atlasTexHeight = h;
    } else {
      const yMin = editor.atlas_dirty_y_min();
      const yMax = Math.min(h, editor.atlas_dirty_y_max());
      if (yMax > yMin) {
        const rowCount = yMax - yMin;
        const subBytes = new Uint8Array(
          this.memory.buffer,
          editor.atlas_ptr() + yMin * w,
          rowCount * w,
        );
        gl.texSubImage2D(
          gl.TEXTURE_2D,
          0,
          0,
          yMin,
          w,
          rowCount,
          gl.RED,
          gl.UNSIGNED_BYTE,
          subBytes,
        );
      }
    }
    editor.clear_atlas_dirty();
  }

  private drawInstancedPass(
    program: WebGLProgram,
    resolutionLoc: WebGLUniformLocation | null,
    vao: WebGLVertexArrayObject,
    instanceVbo: WebGLBuffer,
    currentCapBytes: number,
    data: Float32Array,
    w: number,
    h: number,
    count: number,
    configure?: (gl: WebGL2RenderingContext) => void,
  ): number {
    if (count <= 0) return currentCapBytes;
    const gl = this.gl;
    gl.useProgram(program);
    gl.uniform2f(resolutionLoc, w, h);
    configure?.(gl);
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, instanceVbo);
    let nextCap = currentCapBytes;
    const neededBytes = data.byteLength;
    if (neededBytes > nextCap) {
      nextCap = Math.max(neededBytes, nextCap * 2, 1024);
      gl.bufferData(gl.ARRAY_BUFFER, nextCap, gl.DYNAMIC_DRAW);
    }
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, data);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
    return nextCap;
  }

  private setScissorTopLeft(
    x: number,
    y: number,
    w: number,
    h: number,
    canvasW: number,
    canvasH: number,
  ): void {
    const gl = this.gl;
    const sx = Math.max(0, Math.floor(x));
    const syTop = Math.max(0, Math.floor(y));
    const sxEnd = Math.min(canvasW, Math.ceil(x + w));
    const syBotFromTop = Math.min(canvasH, Math.ceil(y + h));
    const sw = Math.max(0, sxEnd - sx);
    const sh = Math.max(0, syBotFromTop - syTop);
    const sy = Math.max(0, canvasH - syBotFromTop);
    gl.enable(gl.SCISSOR_TEST);
    gl.scissor(sx, sy, sw, sh);
  }

  private drawLayerContents(
    editor: SlimVimEditor,
    idx: number,
    bgAll: Float32Array,
    glyphAll: Float32Array,
    primitiveAll: Float32Array,
    overlayAll: Float32Array,
    w: number,
    h: number,
    bgAlphaScale: number,
  ): void {
    const cx = editor.layer_clip_x(idx);
    const cy = editor.layer_clip_y(idx);
    const cw = editor.layer_clip_w(idx);
    const ch = editor.layer_clip_h(idx);
    if (cw <= 0 || ch <= 0) return;

    this.setScissorTopLeft(cx, cy, cw, ch, w, h);

    const bgStart = editor.layer_bg_start(idx);
    const bgCount = editor.layer_bg_count(idx);
    if (bgCount > 0) {
      this.quadVboCapacityBytes = this.drawInstancedPass(
        this.quadProgram,
        this.quadResolutionLoc,
        this.quadVao,
        this.quadInstanceVbo,
        this.quadVboCapacityBytes,
        bgAll.subarray(bgStart * 8, (bgStart + bgCount) * 8),
        w,
        h,
        bgCount,
        (ctx) => {
          ctx.uniform1f(this.quadAlphaScaleLoc, bgAlphaScale);
        },
      );
    }

    const glyphStart = editor.layer_glyph_start(idx);
    const glyphCount = editor.layer_glyph_count(idx);
    if (glyphCount > 0) {
      this.glyphVboCapacityBytes = this.drawInstancedPass(
        this.glyphProgram,
        this.glyphResolutionLoc,
        this.glyphVao,
        this.glyphInstanceVbo,
        this.glyphVboCapacityBytes,
        glyphAll.subarray(glyphStart * 12, (glyphStart + glyphCount) * 12),
        w,
        h,
        glyphCount,
        (ctx) => {
          ctx.uniform1i(this.glyphAtlasLoc, 0);
          ctx.activeTexture(ctx.TEXTURE0);
          ctx.bindTexture(ctx.TEXTURE_2D, this.atlasTexture);
        },
      );
    }

    const primStart = editor.layer_primitive_start(idx);
    const primCount = editor.layer_primitive_count(idx);
    if (primCount > 0) {
      this.primitiveVboCapacityBytes = this.drawInstancedPass(
        this.primitiveProgram,
        this.primitiveResolutionLoc,
        this.primitiveVao,
        this.primitiveInstanceVbo,
        this.primitiveVboCapacityBytes,
        primitiveAll.subarray(primStart * 12, (primStart + primCount) * 12),
        w,
        h,
        primCount,
      );
    }

    const ovStart = editor.layer_overlay_start(idx);
    const ovCount = editor.layer_overlay_count(idx);
    if (ovCount > 0) {
      this.quadVboCapacityBytes = this.drawInstancedPass(
        this.quadProgram,
        this.quadResolutionLoc,
        this.quadVao,
        this.quadInstanceVbo,
        this.quadVboCapacityBytes,
        overlayAll.subarray(ovStart * 8, (ovStart + ovCount) * 8),
        w,
        h,
        ovCount,
        (ctx) => {
          ctx.uniform1f(this.quadAlphaScaleLoc, 1.0);
        },
      );
    }
  }

  /** Construct fresh TypedArray views over WASM memory.buffer so memory.grow() cannot detach views. */
  prepareFrameViews(editor: SlimVimEditor): PreparedFrameViews {
    return {
      bgAll: this.wasmFloatSlice(editor.bg_ptr(), editor.bg_len()),
      glyphAll: this.wasmFloatSlice(editor.glyph_ptr(), editor.glyph_len()),
      primitiveAll: this.wasmFloatSlice(editor.primitive_ptr(), editor.primitive_len()),
      overlayAll: this.wasmFloatSlice(editor.overlay_ptr(), editor.overlay_len()),
    };
  }

  render(editor: SlimVimEditor): void {
    if (this.disposed) return;
    const gl = this.gl;
    const w = this.canvas.width;
    const h = this.canvas.height;
    this.uploadAtlasIfDirty(editor);

    const { bgAll, glyphAll, primitiveAll, overlayAll } = this.prepareFrameViews(editor);
    const layerCount = typeof editor.layer_count === 'function' ? editor.layer_count() : 0;

    const isTranslucentFloat = (i: number): boolean =>
      editor.layer_kind(i) === LAYER_KIND_OVERLAY &&
      typeof editor.layer_has_blend === 'function' &&
      editor.layer_has_blend(i);

    let hasTranslucentFloats = false;
    for (let i = 0; i < layerCount; i += 1) {
      if (isTranslucentFloat(i)) {
        hasTranslucentFloats = true;
        break;
      }
    }

    const effectiveOpacity = this.reducedPrefMatched ? 1.0 : this.floatingOpacity;
    const useBlur =
      hasTranslucentFloats &&
      effectiveOpacity < 1.0 &&
      this.isBackdropBlurEnabled() &&
      this.ensureBlurTargets(w, h);

    if (useBlur && this.sceneFbo) {
      gl.bindFramebuffer(gl.FRAMEBUFFER, this.sceneFbo);
    } else {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    }
    gl.viewport(0, 0, w, h);
    gl.disable(gl.SCISSOR_TEST);
    gl.clearColor(editor.default_bg_r(), editor.default_bg_g(), editor.default_bg_b(), 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    if (layerCount > 0) {
      for (let i = 0; i < layerCount; i += 1) {
        const isFloat = isTranslucentFloat(i);
        if (isFloat) {
          const cx = editor.layer_clip_x(i);
          const cy = editor.layer_clip_y(i);
          const cw = editor.layer_clip_w(i);
          const ch = editor.layer_clip_h(i);
          if (cw > 0 && ch > 0) {
            if (useBlur) {
              this.blurSceneToOut(w, h, cx, cy, cw, ch);
            }
            this.drawFloatElevationShadow(cx, cy, cw, ch, w, h);
            if (useBlur) {
              this.drawBlurredBackdropInRect(cx, cy, cw, ch, w, h);
            }
          }
          this.drawLayerContents(
            editor,
            i,
            bgAll,
            glyphAll,
            primitiveAll,
            overlayAll,
            w,
            h,
            effectiveOpacity,
          );
        } else {
          this.drawLayerContents(editor, i, bgAll, glyphAll, primitiveAll, overlayAll, w, h, 1.0);
        }
      }
      if (useBlur && this.sceneFbo) {
        this.blitSceneToScreen(w, h);
      }
      gl.disable(gl.SCISSOR_TEST);
      gl.bindVertexArray(null);
      return;
    }

    this.setScissorTopLeft(
      editor.clip_x(),
      editor.clip_y(),
      editor.clip_w(),
      editor.clip_h(),
      w,
      h,
    );

    const bgCount = editor.bg_count();
    if (bgCount > 0) {
      this.quadVboCapacityBytes = this.drawInstancedPass(
        this.quadProgram,
        this.quadResolutionLoc,
        this.quadVao,
        this.quadInstanceVbo,
        this.quadVboCapacityBytes,
        bgAll,
        w,
        h,
        bgCount,
        (ctx) => {
          ctx.uniform1f(this.quadAlphaScaleLoc, 1.0);
        },
      );
    }

    const glyphCount = editor.glyph_count();
    if (glyphCount > 0) {
      this.glyphVboCapacityBytes = this.drawInstancedPass(
        this.glyphProgram,
        this.glyphResolutionLoc,
        this.glyphVao,
        this.glyphInstanceVbo,
        this.glyphVboCapacityBytes,
        glyphAll,
        w,
        h,
        glyphCount,
        (ctx) => {
          ctx.uniform1i(this.glyphAtlasLoc, 0);
          ctx.activeTexture(ctx.TEXTURE0);
          ctx.bindTexture(ctx.TEXTURE_2D, this.atlasTexture);
        },
      );
    }

    const primCount = editor.primitive_count();
    if (primCount > 0) {
      this.primitiveVboCapacityBytes = this.drawInstancedPass(
        this.primitiveProgram,
        this.primitiveResolutionLoc,
        this.primitiveVao,
        this.primitiveInstanceVbo,
        this.primitiveVboCapacityBytes,
        primitiveAll,
        w,
        h,
        primCount,
      );
    }

    const overlayCount = editor.overlay_count();
    if (overlayCount > 0) {
      this.quadVboCapacityBytes = this.drawInstancedPass(
        this.quadProgram,
        this.quadResolutionLoc,
        this.quadVao,
        this.quadInstanceVbo,
        this.quadVboCapacityBytes,
        overlayAll,
        w,
        h,
        overlayCount,
        (ctx) => {
          ctx.uniform1f(this.quadAlphaScaleLoc, 1.0);
        },
      );
    }

    gl.disable(gl.SCISSOR_TEST);
    gl.bindVertexArray(null);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.reducedTransparencyMql?.removeEventListener?.('change', this.onReducedPrefChange);
    this.reducedMotionMql?.removeEventListener?.('change', this.onReducedPrefChange);
    this.reducedTransparencyMql = null;
    this.reducedMotionMql = null;

    const gl = this.gl;
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.bindVertexArray(null);
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
    gl.bindTexture(gl.TEXTURE_2D, null);
    gl.useProgram(null);
    this.disposeBlurTargets();
    gl.deleteVertexArray(this.quadVao);
    gl.deleteVertexArray(this.glyphVao);
    gl.deleteVertexArray(this.primitiveVao);
    gl.deleteVertexArray(this.screenQuadVao);
    gl.deleteBuffer(this.unitQuadVbo);
    gl.deleteBuffer(this.quadInstanceVbo);
    gl.deleteBuffer(this.glyphInstanceVbo);
    gl.deleteBuffer(this.primitiveInstanceVbo);
    gl.deleteTexture(this.atlasTexture);
    gl.deleteProgram(this.quadProgram);
    gl.deleteProgram(this.glyphProgram);
    gl.deleteProgram(this.primitiveProgram);
    gl.deleteProgram(this.blurProgram);
    gl.deleteProgram(this.blitProgram);
  }
}
