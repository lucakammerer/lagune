// The water in the picture of the lagoon moves, and the window is mirrored in it. The picture itself is there without
// this: it only stops moving where there is no WebGL, and for whoever wants less motion.
"use strict";

{
  const VERTEX = `attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }`;

  // All lengths are in CSS pixels from the top left corner of the picture.
  const FRAGMENT = `
    precision highp float;
    uniform sampler2D picture;
    uniform vec2 size;      // of the canvas
    uniform float dots;     // of the screen in a pixel
    uniform vec4 place;     // of the picture: left, top, width, height
    uniform float horizon;  // from the top
    uniform float time;
    uniform vec4 pane;      // the window: left, top, right, bottom
    uniform vec3 glow;      // its colour
    uniform vec4 drops[6];  // x, y, when, how strong

    float wave(vec2 p, vec2 way, float speed) { return sin(dot(p, way) + time * speed); }

    void main() {
      vec2 p = vec2(gl_FragCoord.x, size.y * dots - gl_FragCoord.y) / dots;
      float below = p.y - horizon;
      float near = clamp(below / (place.w * 0.42), 0.0, 1.0);
      // The place on the water, far away smaller. What is close comes towards whoever looks.
      float far = 90.0 / (below + 14.0);
      vec2 w = vec2((p.x - size.x * 0.5) * far * 0.055, far * 26.0);
      float a = wave(w, vec2(0.55, 1.9), 1.0) + 0.6 * wave(w, vec2(-1.1, 2.7), 1.35) + 0.45 * wave(w, vec2(2.3, 4.1), -1.7)
        + 0.3 * wave(w, vec2(-3.7, 6.3), 2.3);
      float b = wave(w, vec2(1.3, 1.1), 0.8) + 0.5 * wave(w, vec2(-2.1, 3.3), 1.5);
      vec2 move = vec2(b * 2.4, a * 2.1) * (0.18 + 1.6 * near);

      float ring = 0.0;
      for (int i = 0; i < 6; i++) {
        float age = time - drops[i].z;
        // A circle on the water is flat for whoever looks over it.
        float flat_ = mix(5.0, 2.2, near);
        float way = length((p - drops[i].xy) * vec2(1.0, flat_));
        float front = age * 105.0;
        float shape = exp(-pow((way - front) / 26.0, 2.0)) * exp(-age * 1.15) * step(0.0, age);
        ring += sin((way - front) * 0.24) * shape * drops[i].w;
      }
      move.y += ring * 9.0;

      float wet = smoothstep(1.0, 16.0, below);
      vec2 from = p + move * wet;
      from.y = mix(p.y, max(from.y, horizon + 2.0), wet);
      vec3 colour = texture2D(picture, (from - place.xy) / place.zw).rgb;
      colour += (ring * 0.16 + a * 0.011 * near) * wet;

      // What stands in the water is seen in it, upside down, and broken into stripes by the waves, the further the more.
      float under = p.y - pane.w;
      if (pane.z > pane.x && under > 0.0) {
        float stripe = sin(under * 0.46 - time * 1.9 + 1.7 * sin(p.x * 0.013 + time * 0.55) + a * 0.5)
          + 0.55 * sin(under * 0.29 + p.x * 0.021 + time * 1.2);
        float shift = stripe * (0.8 + under * 0.16);
        float corner = max(16.0 - under, 0.0);
        float inset = 16.0 - sqrt(256.0 - corner * corner);
        float soft = 1.5 + under * 0.12;
        float side = smoothstep(-soft, soft, p.x + shift - pane.x - inset) * smoothstep(-soft, soft, pane.z - inset - p.x - shift);
        float broken = mix(1.0, smoothstep(-0.7, 0.9, stripe), clamp(under / 46.0, 0.0, 1.0));
        colour = mix(colour, glow, side * broken * 0.62 * exp(-under / 44.0));
      }
      gl_FragColor = vec4(colour, wet);
    }`;

  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  /** Whether the graphics card is, as soon as one of them has asked it. */
  let isQuick;
  for (const view of document.querySelectorAll(".view")) water(view);

  function water(view) {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl", {
      alpha: true,
      premultipliedAlpha: false,
      antialias: false,
      powerPreference: "low-power",
      // Without a graphics card there is only the picture, or the page would be slow.
      failIfMajorPerformanceCaveat: true,
    });
    if (!gl) return;
    const pane = view.parentNode.querySelector(".window");
    const program = gl.createProgram();
    for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
    gl.useProgram(program);
    const u = (name) => gl.getUniformLocation(program, name);
    const uniforms = Object.fromEntries(["size", "dots", "place", "horizon", "time", "pane", "glow", "drops"].map((it) => [it, u(it)]));
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const at = gl.getAttribLocation(program, "at");
    gl.enableVertexAttribArray(at);
    gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const [key, value] of [["MIN_FILTER", "LINEAR"], ["MAG_FILTER", "LINEAR"], ["WRAP_S", "CLAMP_TO_EDGE"], ["WRAP_T", "CLAMP_TO_EDGE"]]) {
      gl.texParameteri(gl.TEXTURE_2D, gl[`TEXTURE_${key}`], gl[value]);
    }

    const drops = Array.from({ length: 6 }, () => [0, 0, -99, 0]);
    let next = 0;
    let shown = "";
    let isSeen = false;
    let running = 0;
    let last = 0;
    let time = 0;
    /** How many pictures came late, of which the very late ones count up to three times, and one less for each that did not. With a slow graphics card the water would slow down the page. */
    let late = 0;
    view.append(canvas);

    /** The picture of the style: another one on a phone, and another one in the dark. */
    async function load() {
      const url = /url\("(.*?)"\)/.exec(getComputedStyle(view).backgroundImage)?.[1];
      if (!url || url === shown) return;
      shown = url;
      const image = new Image();
      image.src = url;
      try {
        await image.decode();
      } catch {
        return;
      }
      if (url !== shown) return;
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, image);
      measure();
      isQuick ??= quick();
      if (!isQuick) return end();
      canvas.dataset.ready = "";
      go();
    }

    function end() {
      canvas.remove();
      late = Infinity;
    }

    /** Draws a quarter of a picture before the water begins. While each one takes long, Chrome forgets to scroll when
     * somebody presses a key, so it would be too late to find out from the first ones. */
    function quick() {
      gl.viewport(0, 0, canvas.width / 2, canvas.height / 2);
      let took = Infinity;
      // The first one also waits for the shader and for the picture.
      for (let tries = 3; tries && took > 12; tries -= 1) {
        const begun = performance.now();
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        // Nothing else waits until it is drawn.
        gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
        took = performance.now() - begun;
      }
      gl.viewport(0, 0, canvas.width, canvas.height);
      return took <= 12;
    }

    function measure() {
      const { clientWidth: width, clientHeight: height } = view;
      // No more dots than are needed for something so soft.
      const dots = Math.min(devicePixelRatio, 1.5);
      canvas.width = Math.round(width * dots);
      canvas.height = Math.round(height * dots);
      gl.viewport(0, 0, canvas.width, canvas.height);
      const style = getComputedStyle(view);
      const [across, down] = style.backgroundSize.split(" ").map(parseFloat);
      const top = parseFloat(style.backgroundPositionY);
      gl.uniform2f(uniforms.size, width, height);
      gl.uniform1f(uniforms.dots, dots);
      gl.uniform4f(uniforms.place, (width - across) / 2, top, across, down);
      gl.uniform1f(uniforms.horizon, top + down * parseFloat(style.getPropertyValue("--share")));
      const frame = pane?.checkVisibility() ? pane.getBoundingClientRect() : undefined;
      const own = view.getBoundingClientRect();
      if (frame) gl.uniform4f(uniforms.pane, frame.left - own.left, frame.top - own.top, frame.right - own.left, frame.bottom - own.top);
      const glow = (pane && getComputedStyle(pane).backgroundColor.match(/[\d.]+/g)) || [0, 0, 0];
      gl.uniform3f(uniforms.glow, ...glow.slice(0, 3).map((it) => it / 255));
    }

    function draw(now) {
      running = 0;
      late = now - last > 45 ? late + 1 + Math.min((now - last - 45) / 50, 2) : Math.max(late - 1, 0);
      if (late > 10) return;
      time += Math.min(now - last, 50) / 1000;
      last = now;
      gl.uniform1f(uniforms.time, time);
      gl.uniform4fv(uniforms.drops, drops.flat());
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      go();
    }
    function go() {
      if (!running && isSeen && !calm.matches && late <= 10 && "ready" in canvas.dataset) running = requestAnimationFrame(draw);
    }

    /** Whoever moves over the water leaves rings on it. */
    let from = [0, 0];
    view.parentNode.addEventListener("pointermove", ({ clientX, clientY, target }) => {
      if (Math.hypot(clientX - from[0], clientY - from[1]) < 70 || target.closest("a, button, .window")) return;
      from = [clientX, clientY];
      const own = view.getBoundingClientRect();
      drops[next] = [clientX - own.left, clientY - own.top, time, 1];
      next = (next + 1) % drops.length;
    });

    new IntersectionObserver(([entry]) => {
      isSeen = entry.isIntersecting;
      last = performance.now();
      if (isSeen) void load();
      go();
    }, { rootMargin: "200px" }).observe(view);
    new ResizeObserver(() => {
      void load();
      if (!shown) return;
      measure();
      if (!("ready" in canvas.dataset)) return;
      // A larger picture can take much longer.
      if (isQuick &&= quick()) gl.drawArrays(gl.TRIANGLES, 0, 3);
      else end();
    }).observe(view);
    const again = () => {
      canvas.hidden = calm.matches;
      void load();
      measure();
      go();
    };
    again();
    calm.addEventListener("change", again);
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", again);
    new MutationObserver(again).observe(document.documentElement, { attributeFilter: ["data-theme"] });
  }
}
