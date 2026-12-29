// The website from the disk, with the policy of the server, and the demo from a running `lagune-server site`, so that
// nothing has to be built after a change: node preview.mjs 4970 <port of that server>
import { createServer, request } from 'node:http'; import { readFileSync } from 'node:fs';
const S = new URL('../site/', import.meta.url).pathname, [,, port, up] = process.argv;
const T = { html: 'text/html', css: 'text/css', js: 'text/javascript', svg: 'image/svg+xml', png: 'image/png', webp: 'image/webp', ico: 'image/x-icon' };
const P = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'";
createServer((q, r) => {
  const path = q.url.split('?')[0], n = { '/': 'index.html', '/en': 'en.html', '/datenschutz': 'datenschutz.html', '/favicon.ico': 'favicon.ico' }[path] ?? /^\/site\/([\w.-]+)$/.exec(path)?.[1];
  if (n) { try { const b = readFileSync(S + n); r.writeHead(200, { 'content-type': T[n.split('.').pop()], 'content-security-policy': P, 'cache-control': 'no-store', 'cross-origin-opener-policy': 'same-origin', 'referrer-policy': 'no-referrer' }); return r.end(b); } catch { return r.writeHead(404).end(); } }
  q.pipe(request({ host: '127.0.0.1', port: up, path: q.url, method: q.method, headers: q.headers }, a => { r.writeHead(a.statusCode, a.headers); a.pipe(r); }).on('error', () => r.writeHead(502).end()));
}).listen(+port, '127.0.0.1');
