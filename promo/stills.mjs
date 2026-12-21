/** Render the link preview and both portrait cards from the workbench captures. */
import { createCanvas, GlobalFonts, loadImage, Path2D } from '@napi-rs/canvas'
import { writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const assets = root + '.github/assets/'
for (const weight of ['SemiBold', 'Regular']) {
  if (!GlobalFonts.registerFromPath(root + 'assets/fonts/IBMPlexSans-' + weight + '.ttf', weight))
    throw new Error('Missing IBM Plex Sans ' + weight)
}
const logo = await loadImage(root + 'assets/icon.png')
const library = await loadImage(assets + 'workbench.png')
const transfer = await loadImage(assets + 'transfer.png')
const navy = '#122454', blue = '#193bd1', paper = '#f3f6ff', sky = '#c3d5ff', gold = '#ffbc3a'

function board(w, h, color) {
  const canvas = createCanvas(w, h)
  const g = canvas.getContext('2d')
  g.imageSmoothingQuality = 'high'
  g.fillStyle = color
  g.fillRect(0, 0, w, h)
  function label(text, x, y, size, color, align = 'left', font = 'SemiBold') {
    g.font = size + 'px "' + font + '"'
    g.fillStyle = color
    g.textAlign = align
    g.fillText(text, x, y)
  }
  function brand(x, y, size, color) {
    g.drawImage(logo, x, y, size, size)
    label('harness-bridge', x + size * 1.2, y + size * .7, size * .59, color)
  }
  function spark(x, y, r, color) {
    g.save()
    g.translate(x, y)
    g.scale(r, r)
    g.fillStyle = color
    g.fill(new Path2D('M0 -1 Q.08 -.1 .9 0 Q.08 .1 0 1 Q-.08 .1 -.9 0 Q-.08 -.1 0 -1'))
    g.restore()
  }
  function window(image, crop, x, y, width, angle = 0) {
    const [left, top, cw, ch] = crop
    const height = width * ch / cw
    const edge = width * .016
    g.save()
    g.translate(x, y)
    g.rotate(angle)
    g.shadowColor = '#04123136'
    g.shadowBlur = width * .08
    g.shadowOffsetY = width * .04
    g.beginPath()
    g.roundRect(-edge, -edge, width + edge * 2, height + edge * 2, edge * 3)
    g.fillStyle = '#07183b'
    g.fill()
    g.shadowColor = 'transparent'
    g.beginPath()
    g.roundRect(0, 0, width, height, edge * 2)
    g.clip()
    g.drawImage(image, left, top, cw, ch, 0, 0, width, height)
    g.restore()
  }
  function arch(x, y, color) {
    g.beginPath()
    g.arc(x, y, 422, Math.PI, Math.PI * 2)
    g.strokeStyle = color
    g.lineWidth = 192
    g.stroke()
  }
  function save(name) {
    writeFileSync(assets + name + '.png', canvas.toBuffer('image/png'))
  }
  return { label, brand, window, spark, arch, save }
}

// Crops from the session list and the confirmation pane, in capture pixels.
const list = [322, 103, 937, 1121]
const review = [1262, 103, 598, 1121]
const landscape = board(1280, 640, paper)
landscape.brand(66, 125, 70, navy)
landscape.label('Switch tools.', 62, 310, 72, navy)
landscape.label('Keep your place.', 62, 391, 72, blue)
landscape.label('Move coding sessions across 11 tools.', 66, 480, 26, navy, 'left', 'Regular')
landscape.window(library, list, 667, 54, 442)
landscape.window(library, review, 947, 121, 257)
landscape.spark(1185, 58, 38, gold)
landscape.spark(1138, 85, 17, blue)
landscape.save('social-preview')

function portrait(name, image, crop, title, subtitle, bg, fg, accent, angle) {
  const art = board(1080, 1350, bg)
  art.brand(336, 65, 76, fg)
  art.label(title, 540, 255, 85, fg, 'center')
  art.label(subtitle, 540, 336, 38, fg, 'center', 'Regular')
  art.arch(angle > 0 ? 907 : 173, 1350, accent)
  const x = angle > 0 ? 90 : 965
  art.spark(x, 555, 63, accent)
  art.spark(x + (angle > 0 ? 45 : -62), 473, 25, accent)
  art.window(image, crop, angle > 0 ? 185 : 192, 430, angle > 0 ? 772 : 636, angle)
  art.save(name)
}
portrait('sessions', library, list, 'Find the right session.', 'Search conversations across 15 sources.', sky, navy, blue, .045)
portrait('preview', transfer, review, 'Preview the move.', 'Check the destination before you transfer.', navy, paper, gold, -.045)
