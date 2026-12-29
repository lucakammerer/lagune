// Makes the pictures of the lagoon on the website out of a panorama (see ../site/SOURCES.md), by day and in the evening:
//   curl -o bell_park_pier.jpg 'https://dl.polyhaven.org/file/ph-assets/HDRIs/extra/Tonemapped%20JPG/bell_park_pier.jpg'
//   node scene.mjs jobs.json [only names with this]
//   for i in day dusk; do magick $i.png -quality 80 -define webp:method=6 ../site/$i.webp; done
//   for i in day-small dusk-small; do magick $i.png -quality 74 -define webp:method=6 ../site/$i.webp; done
// `horizon` and the shape of a picture are also in site.css, as --share and --shape of .view.
import { chromium } from 'playwright-core';
import { readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
const FRAG = readFileSync(new URL('scene.frag', import.meta.url), 'utf8');
const jobs = JSON.parse(readFileSync(process.argv[2], 'utf8')).filter(j => !process.argv[3] || j.out.includes(process.argv[3]));
const s = createServer((q, r) => { if (q.url === '/') { r.setHeader('content-type', 'text/html'); r.end('<canvas></canvas>'); } else { try { r.end(readFileSync(new URL('.' + q.url, import.meta.url))); } catch { r.writeHead(404).end(); } } }).listen(0);
const b = await chromium.launch({ channel: 'chrome', headless: true, args: ['--ignore-gpu-blocklist'] });
const p = await b.newPage(); p.on('console', m => console.log(m.text()));
await p.goto(`http://127.0.0.1:${s.address().port}/`);
for (const j of jobs) {
  const d = await p.evaluate(async ({ j, FRAG }) => {
    const c = document.createElement('canvas'); c.width = j.w; c.height = j.h;
    const g = c.getContext('webgl2', { preserveDrawingBuffer: true });
    const im = new Image(); im.src = j.src; await im.decode();
    const sh = (t, x) => { const o = g.createShader(t); g.shaderSource(o, x); g.compileShader(o); if (!g.getShaderParameter(o, g.COMPILE_STATUS)) console.log(g.getShaderInfoLog(o)); return o; };
    const P = g.createProgram();
    g.attachShader(P, sh(g.VERTEX_SHADER, '#version 300 es\nvoid main(){vec2 p=vec2(gl_VertexID%2*4-1,gl_VertexID/2*4-1);gl_Position=vec4(p,0,1);}'));
    g.attachShader(P, sh(g.FRAGMENT_SHADER, FRAG)); g.linkProgram(P); g.useProgram(P);
    g.bindTexture(g.TEXTURE_2D, g.createTexture());
    g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, im); g.generateMipmap(g.TEXTURE_2D);
    g.texParameteri(g.TEXTURE_2D, g.TEXTURE_MIN_FILTER, g.LINEAR_MIPMAP_LINEAR); g.texParameteri(g.TEXTURE_2D, g.TEXTURE_WRAP_S, g.REPEAT); g.texParameteri(g.TEXTURE_2D, g.TEXTURE_WRAP_T, g.CLAMP_TO_EDGE);
    g.uniform2f(g.getUniformLocation(P, 'size'), j.w, j.h);
    for (const [k, v] of Object.entries(j.u)) g.uniform1f(g.getUniformLocation(P, k), v);
    g.viewport(0, 0, j.w, j.h); g.drawArrays(g.TRIANGLES, 0, 3);
    return c.toDataURL('image/png').split(',')[1];
  }, { j, FRAG });
  writeFileSync(j.out, Buffer.from(d, 'base64'));
}
await b.close(); s.close();
