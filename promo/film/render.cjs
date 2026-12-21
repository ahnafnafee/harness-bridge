/* Run npm ci and npm run film from promo/. FFmpeg needs libx264 and libwebp_anim. */
const { createCanvas, loadImage, GlobalFonts } = require('@napi-rs/canvas');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const { mkdirSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');

process.chdir(join(__dirname, '../..'));
const dir = '.github/assets/';
if (!GlobalFonts.registerFromPath('assets/fonts/GoogleSans.woff2', 'BridgeSans')) {
  throw Error('Missing bundled Google Sans');
}

const navy = '#122454', cobalt = '#193bd1', paper = '#f3f6ff', ice = '#c3d5ff', gold = '#ffbc3a';
const scenes = [
  [paper, ice, navy, cobalt, 'Switch tools.', 'Keep your place.', 'Move a session from Claude Code to Codex.'],
  [ice, cobalt, navy, cobalt, 'Find the right', 'conversation.', 'Search by session, project or tool.'],
  [navy, cobalt, paper, gold, 'Preview', 'the move.', 'The original session stays intact.']
];
const beat = 3.5;
const ease = t => 1 - Math.pow(1 - Math.max(0, Math.min(1, t)), 4);

function label(ctx, value, x, y, size, max, color, weight = 700) {
  const setSize = n => {
    ctx.font = weight + ' ' + n + 'px BridgeSans';
    ctx.letterSpacing = -(weight === 700 ? .025 : .01) * n + 'px';
  };
  setSize(size);
  const width = ctx.measureText(value).width;
  if (width > max) setSize(size * max / width);
  ctx.fillStyle = color;
  ctx.fillText(value, x, y);
}

// Trace the span of the bridge mark behind the session window.
function span(ctx, x, y, radius, color, t) {
  const start = -Math.PI * .97, end = -Math.PI * .03;
  const angle = start + (end - start) * (.18 + .64 * (1 - Math.cos(Math.PI * t / beat)) / 2);
  ctx.save();
  ctx.translate(x, y);
  ctx.lineCap = 'round';
  ctx.strokeStyle = color;
  ctx.lineWidth = radius * .23;
  ctx.beginPath();
  ctx.arc(0, 0, radius, start, end);
  ctx.stroke();
  ctx.fillStyle = gold;
  ctx.beginPath();
  ctx.arc(radius * Math.cos(angle), radius * Math.sin(angle), radius * .073, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
}

function windowCrop(ctx, image, crop, center, w, angle) {
  const [x,y,sw,sh] = crop, h = w * sh/sw;
  ctx.save();
  ctx.translate(...center);
  ctx.rotate(angle);
  function rect(pad) {
    ctx.beginPath();
    ctx.roundRect(-w/2-pad, -h/2-pad, w+pad*2, h+pad*2, 20+pad);
  }
  ctx.shadowColor = '#06103240';
  ctx.shadowBlur = 35;
  ctx.shadowOffsetY = 18;
  ctx.fillStyle = '#091436';
  rect(9);
  ctx.fill();
  ctx.shadowColor = 'transparent';
  rect(0);
  ctx.clip();
  ctx.imageSmoothingQuality = 'high';
  ctx.drawImage(image, x, y, sw, sh, -w/2, -h/2, w, h);
  ctx.restore();
}

function render(ctx, assets, scene, time, tall) {
  const [bg, arc, ink, accent, first, second, sub] = scenes[scene];
  const w = tall ? 1080 : 1600, h = tall ? 1920 : 900;
  const center = tall ? 540 : 1190, mid = tall ? 1260 : 475;
  const intro = scene ? 1 - ease(time/.8) : 0;
  ctx.fillStyle = bg;
  ctx.fillRect(0,0,w,h);
  span(ctx, center, mid + (tall ? 75 : 0), (tall ? 560 : 357)*(1-intro*.2), arc, time);

  const {workbench, transfer, mark} = assets;
  const rise = 110 * intro;
  // Frame the three panes separately so body copy stays readable on a phone.
  if (!scene) {
    const zoom = .965 + .035 * ease(time/2);
    windowCrop(ctx, workbench, [1000, 16, 424, 868],
      [center + (tall ? 233 : 162), mid + 18], (tall ? 478 : 327)*zoom, .075);
    windowCrop(ctx, transfer, [248, 16, 736, 868],
      [center - (tall ? 154 : 124), mid + 26], (tall ? 604 : 444)*zoom, -.055);
  } else if (scene === 1) {
    // Move from the search field to the active session while keeping its title in frame.
    const zoom = ease((time-.7)/1.8);
    windowCrop(ctx, transfer, [248+5*zoom, 16+154*zoom, 736-316*zoom, 555-273*zoom],
      [center, mid + rise + 45], (tall ? 872 : 626) + 72*zoom, .045*intro);
  } else {
    windowCrop(ctx, transfer, [1000, 16, 424, 290],
      [center, mid + rise + 42], tall ? 904 : 661, -.05*intro);
  }

  const left = tall ? 540 : 84, top = tall ? 169 : 222;
  const sx = tall ? 309 : left;
  ctx.save();
  ctx.drawImage(mark, sx, top-60, 78, 78);
  label(ctx, 'harness-bridge', sx+93, top-4, 53, 370, ink);
  ctx.textAlign = tall ? 'center' : 'left';
  [first, second].forEach((value, n) => {
    const a = scene ? ease((time - .085*n)/.56) : 1;
    ctx.globalAlpha = a;
    const y = (tall ? 366 : 385) + n * (tall ? 122 : 101) + (1-a)*44;
    label(ctx, value, left, y, tall ? 124 : 96, tall ? 975 : 713, n ? accent : ink);
  });
  ctx.globalAlpha = scene ? ease((time-.16)/.55) : 1;
  label(ctx, sub, left, tall ? 588 : 577, tall ? 46 : 35, tall ? 957 : 705, ink, 500);
  if (scene === 2) {
    label(ctx, 'github.com/ahnafnafee/harness-bridge', left, tall ? 668 : 692,
      tall ? 42 : 33, tall ? 923 : 690, ice);
  }
  ctx.restore();
}

async function encode(assets, name, w, h, fps) {
  const tall = h > w, webp = name.endsWith('.webp');
  const codec = webp
    ? ['-c:v','libwebp_anim','-quality','80','-compression_level','3','-loop','0']
    : ['-c:v','libx264','-preset','veryfast','-crf','16','-pix_fmt','yuv420p','-movflags','+faststart'];
  const child = spawn('ffmpeg', ['-v','error','-y','-f','rawvideo','-pix_fmt','rgba','-s',
    w+'x'+h,'-r', String(fps),'-i','-', ...codec,dir+name], {stdio:['pipe','inherit','inherit']});
  const done = once(child, 'close');
  const canvas = createCanvas(w,h), ctx = canvas.getContext('2d');
  ctx.scale(w/(tall ? 1080 : 1600), h/(tall ? 1920 : 900));
  for (let scene = 0; scene < scenes.length; scene++) {
    for (let frame = 0; frame < beat * fps; frame++) {
      render(ctx, assets, scene, frame / fps, tall);
      if (!scene && !frame && !webp && !tall) {
        writeFileSync(dir+'trailer-poster.webp',canvas.toBuffer('image/webp',94));
      }
      if (!child.stdin.write(canvas.data())) await once(child.stdin,'drain');
    }
  }
  child.stdin.end();
  if ((await done)[0]) throw Error('Encoding failed for ' + name);
  console.log(name);
}

async function main() {
  const assets = {
    mark: await loadImage('assets/icon.png'),
    workbench: await loadImage(dir+'workbench.png'),
    transfer: await loadImage(dir+'transfer.png')
  };
  if (process.argv.includes('--sample')) {
    mkdirSync('target', {recursive:true});
    for (const tall of [false,true]) {
      const w = tall ? 1080 : 1600, h = tall ? 1920 : 900;
      const canvas = createCanvas(w*1.05,h*.35), ctx = canvas.getContext('2d');
      ctx.scale(.35,.35);
      for (let i=0; i<3; i++) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(0,0,w,h);
        ctx.clip();
        render(ctx,assets,i,2.9,tall);
        ctx.restore();
        ctx.translate(w,0);
      }
      writeFileSync('target/film-'+tall+'.png',canvas.toBuffer('image/png'));
    }
    return;
  }
  await encode(assets, 'bridge-demo.mp4',1600,900,30);
  await encode(assets, 'bridge-story.mp4',1080,1920,30);
  await encode(assets, 'bridge-preview.webp',960,540,14);
}
main().catch(error => {console.error(error); process.exitCode = 1;});
