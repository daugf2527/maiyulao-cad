const CORNERS = 'attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }'

/**
 * A light that flows along the bottom, seen through ribbed glass. Every rib is a lens: it shows a wider piece of the
 * light than it covers, so the light breaks at each edge and leans inside the rib.
 */
const LIGHT = `
precision highp float;
uniform vec2 size;
uniform float time;
uniform float push;
uniform float ribs;
uniform float bright;
uniform vec3 color;

float grain(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }

/* Bends the bottom line, so some waves are wide and others narrow. */
float bend(float x) {
  return x + 0.09 * sin(x * 5.1 - time * 0.47) + 0.045 * sin(x * 12.7 + time * 0.83);
}
/* Waves of different length and speed, which grow and fade on their own. They never line up the same way again. */
float swell(float x) {
  float big = sin(x * 6.3 + time * 0.9) * (0.65 + 0.35 * sin(x * 2.7 - time * 0.41));
  float middle = sin(x * 13.1 - time * 1.37 + 2.0) * (0.5 + 0.5 * sin(x * 4.3 + time * 0.58));
  float small = sin(x * 23.7 + time * 2.1) * (0.5 + 0.5 * sin(x * 7.9 - time * 0.73));
  return 0.55 * big + 0.32 * middle + 0.13 * small;
}
/* How high the light reaches at a place, from 0 at the bottom to 1 at the top. */
float reach(float x) {
  return max(0.16, 0.6 + 0.58 * swell(bend(x)) + 0.14 * push);
}
/* The bright crest. It rises out of the bottom and sinks again. */
float crest(float x) {
  return 0.02 + 0.5 * swell(bend(x) * 0.86 + 1.7 - time * 0.06) + 0.06 * push;
}

void main() {
  vec2 p = gl_FragCoord.xy / size;
  float rib = p.x * ribs;
  float inside = fract(rib) - 0.5;
  float x = (floor(rib) + 0.5 + inside * 2.6) / ribs;
  /* The lens also leans, so the crest breaks into slanted strokes. */
  float lean = inside * 0.13;

  float body = clamp(1.0 - (p.y + lean * 0.5) / reach(x), 0.0, 1.0);
  body = body * body * (1.6 - 0.6 * body);
  float away = p.y + lean - crest(x);
  /* Sharp above the crest and soft below it, as light on water. */
  float shine = exp(-away * away / (away > 0.0 ? 0.006 : 0.03));
  shine *= clamp(0.58 + 0.42 * sin(x * 7.3 + time * 1.1) * sin(x * 2.9 - time * 0.6) + 0.3 * push, 0.0, 1.0);

  /* The dark side of every rib. It is clear in the bright part and hardly there in the rest. */
  float shade = smoothstep(-0.1, 0.5, inside);
  float strength = clamp(body * 0.85 + shine * 0.55, 0.0, 1.0) * (1.0 - shade * (0.12 + 0.3 * shine));
  strength += (grain(gl_FragCoord.xy) - 0.5) * 0.07 * strength;
  vec3 tone = mix(color * mix(0.8, 1.0, body), mix(color, vec3(1.0), bright), clamp(shine * (1.0 - shade * 0.7), 0.0, 1.0));
  gl_FragColor = vec4(tone * strength, strength);
}`

/** The width of one rib, in pixels of the page. */
const RIB = 7

type Look = { time: number; push: number; bright: number; color: number[]; ribs: number }

/** Null when the browser cannot draw it. The bar works without it. */
function start(): ((width: number, height: number, look: Look) => HTMLCanvasElement) | null {
  const canvas = document.createElement('canvas')
  const gl = canvas.getContext('webgl', { antialias: false })
  const program = gl?.createProgram()
  if (!gl || !program) return null
  for (const [type, source] of [[gl.VERTEX_SHADER, CORNERS], [gl.FRAGMENT_SHADER, LIGHT]] as const) {
    const shader = gl.createShader(type)
    if (!shader) return null
    gl.shaderSource(shader, source)
    gl.compileShader(shader)
    gl.attachShader(program, shader)
  }
  gl.linkProgram(program)
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null
  gl.useProgram(program)
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer())
  // One triangle that is larger than the picture.
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW)
  const at = gl.getAttribLocation(program, 'at')
  gl.enableVertexAttribArray(at)
  gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0)
  const place = (name: string) => gl.getUniformLocation(program, name)
  const [size, time, push, ribs, bright, color] = [place('size'), place('time'), place('push'), place('ribs'), place('bright'), place('color')]

  return (width, height, look) => {
    if (canvas.width !== width) canvas.width = width
    if (canvas.height !== height) canvas.height = height
    gl.viewport(0, 0, width, height)
    gl.uniform2f(size, width, height)
    gl.uniform1f(time, look.time)
    gl.uniform1f(push, look.push)
    gl.uniform1f(ribs, look.ribs)
    gl.uniform1f(bright, look.bright)
    gl.uniform3fv(color, look.color)
    gl.drawArrays(gl.TRIANGLES, 0, 3)
    return canvas
  }
}

/** Starting takes longer than a frame. One light for the whole page is ready when the bar flies into the chat. */
let light: ReturnType<typeof start> | undefined

/** Draws the light at a time. `push` from 0 to 1 lifts it. Its colour is the text colour of the canvas. */
export function drawLight(target: HTMLCanvasElement, time: number, push: number) {
  const { width, height, clientWidth } = target
  if (width === 0 || height === 0) return
  light ??= start()
  const pen = target.getContext('2d')
  if (!light || !pen) return
  // Read each time, because the person can change between light and dark.
  const style = getComputedStyle(target)
  const color = (style.color.match(/[\d.]+/g) ?? []).slice(0, 3).map((part) => Number(part) / 255)
  const drawn = light(width, height, { time, push, color, bright: Number(style.getPropertyValue('--bright')), ribs: Math.max(1, Math.round(clientWidth / RIB)) })
  pen.clearRect(0, 0, width, height)
  pen.drawImage(drawn, 0, 0)
}
