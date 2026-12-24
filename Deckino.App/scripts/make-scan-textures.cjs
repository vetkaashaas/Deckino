/* global __dirname */
// Rebuild only when the celebration artwork changes. No app dependency required.
// npm install --prefix "$env:TEMP/deckino-texture-tools" @resvg/resvg-js@2.6.2
// $env:NODE_PATH = "$env:TEMP/deckino-texture-tools/node_modules"
// node scripts/make-scan-textures.cjs
const { mkdirSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const { Resvg } = require('@resvg/resvg-js');

const output = join(__dirname, '../assets/images/scan');
mkdirSync(output, { recursive: true });
const palette = ['#fffad4', '#ffcd4a', '#ffffff'];

// These layers share a 258 x 360 card centred at the origin. Keep the
// decoded size bounded independently of screen density and scan count.
function bake(name, width, height, density, body) {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width * density}" height="${height * density}"
    viewBox="${-width/2} ${-height/2} ${width} ${height}">${body}</svg>`;
  writeFileSync(join(output, name + '.png'), new Resvg(svg).render().asPng());
}

function burstPaths(count, shape, opacity = 1) {
  const paths = ['', '', ''];
  for (let i = 0; i < count; i++) {
    const angle = i * 2.39996 + (shape === 'shard' ? .23 : 0);
    const dx = Math.cos(angle);
    const dy = Math.sin(angle);
    const edge = Math.min(129 / Math.abs(dx), 180 / Math.abs(dy));
    const r = edge + 13 + (i * 37) % (shape === 'ray' ? 94 : 58);
    const x = Math.round(r * dx);
    const y = Math.round(r * dy);
    if (shape === 'ray') {
      const w = i % 5 ? 1 : 7;
      const beam = edge + 2;
      paths[i % 3] += `M${beam * dx + w * dy} ${beam * dy - w * dx}L${x} ${y}L${beam * dx - w * dy} ${beam * dy + w * dx}Z`;
    } else if (shape === 'shard') {
      const h = 3 + i % 7;
      const lean = i % 9 - 4;
      paths[i % 3] += `M${x + lean} ${y - h}L${x + 2} ${y}L${x - lean} ${y + h}L${x - 2} ${y}Z`;
    } else {
      const w = i % 9 ? 1 + i % 3 : 14;
      paths[i % 3] += `M${x} ${y-w}q0 ${w} ${w} ${w}q-${w} 0 -${w} ${w}q0 -${w} -${w} -${w}q${w} 0 ${w} -${w}Z`;
    }
  }
  return paths.map((d, i) => `<path d="${d}" fill="${palette[i]}" opacity="${opacity}"/>`).join('');
}

function halo(nova) {
  const shadow = (spread, color, blur) => `
    <rect x="${-129-spread}" y="${-180-spread}" width="${258+2*spread}" height="${360+2*spread}"
      rx="${13+spread}" fill="${color}" filter="url(#${blur})"/>`;
  return `
    <defs>
      <filter id="gold" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="13"/></filter>
      <filter id="violet" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="29"/></filter>
      <mask id="outside" maskUnits="userSpaceOnUse" x="-270" y="-270" width="540" height="540">
        <rect x="-270" y="-270" width="540" height="540" fill="white"/>
        <rect x="-129" y="-180" width="258" height="360" rx="13"/>
      </mask>
    </defs>
    <g mask="url(#outside)">
      ${nova ? shadow(13, '#ad52ff', 'violet') : ''}
      ${shadow(nova ? 8 : 7, nova ? '#ffcf56' : '#ffae31', 'gold')}
    </g>
    <rect x="-128" y="-179" width="256" height="358" rx="12" fill="none"
      stroke="${nova ? '#fff4ba' : '#fff5b5'}" stroke-width="2"/>`;
}

const stars = burstPaths(85, 'star');
bake('starburst', 470, 540, 1.6, burstPaths(120, 'ray', .55) + stars);
bake('supernova', 470, 540, 1.6, burstPaths(120, 'ray', .28) + stars);
bake('gold-frame', 410, 510, 1.6, burstPaths(68, 'shard') + `
  <rect x="-141" y="-192" width="282" height="384" rx="18" fill="none" stroke="#fff6bf" stroke-width="2"/>
  <rect x="-147" y="-198" width="294" height="396" rx="22" fill="none" stroke="#f2d27a" stroke-dasharray="2 5"/>` + halo(false));
bake('violet-frame', 450, 540, 1.2, halo(true));
bake('orbits', 460, 490, 2, `
  <g transform="rotate(-26)" fill="none">
    <ellipse rx="211" ry="240" stroke="#d5a4ff" stroke-width="3" stroke-dasharray="175 30 5 16 96 20"/>
    <ellipse rx="220" ry="245" stroke="#fff4ac" stroke-width="1.5" stroke-dasharray="70 8 9 6 90 13"/>
    <ellipse rx="201" ry="228" stroke="#ffdc88" stroke-dasharray="4 6"/>
  </g>`);

// A tight crop lets both comets share one small texture.
bake('comet', 248, 168, 2, `
  <g transform="translate(66 176)">
    <path d="M-155 -128 Q-97 -249 53 -211" fill="none" stroke="#c496ff" stroke-width="8" opacity=".6"/>
    <path d="M-155 -128 Q-97 -249 53 -211" fill="none" stroke="#fffde3" stroke-width="2"/>
    <path d="M0 -34 Q3 -3 32 0 Q3 3 0 34 Q-3 3 -32 0 Q-3 -3 0 -34" transform="translate(-155 -128)" fill="#fff4bd"/>
  </g>`);

// Stretch this short alpha ramp along the streak, then rotate it inside the card.
bake('sheen', 136, 4, 1, `
  <defs><linearGradient id="shine">
    <stop stop-color="#fffcd7" stop-opacity="0"/>
    <stop offset=".57" stop-color="#fffcd7" stop-opacity=".52"/>
    <stop offset="1" stop-color="#fffcd7" stop-opacity="0"/>
  </linearGradient></defs>
  <rect x="-68" y="-2" width="136" height="4" fill="url(#shine)"/>`);

// Include the shadow margins inside the flight's hardware layer so they
// survive rasterization. The opaque card covers the middle of the shadow.
for (const gold of [false, true]) {
  bake(gold ? 'flight-gold' : 'flight-shadow', 378, 480, 1, `
    <defs><filter id="blur" x="-50%" y="-50%" width="200%" height="200%">
      <feGaussianBlur stdDeviation="${gold ? 16 : 12}"/>
    </filter></defs>
    <rect ${gold ? 'x="-135" y="-186" width="270" height="372"' : 'x="-129" y="-172" width="258" height="360"'}
      rx="15" fill="${gold ? '#f2d27a' : '#000'}" opacity="${gold ? .85 : .5}" filter="url(#blur)"/>`);
}
