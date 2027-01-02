/**
 * What the AI reads about the tool `draw`. An AI program cuts a long description without a word, so `DRAW` is short, and
 * all the rest is in `DRAWING`, which prompt.ts puts into the instructions. The signatures are those of `maiyulao-cad eval --dts`,
 * without what the draft cannot have.
 */
import { BUILDINGS } from './buildings.ts'
import { MAX_STEPS } from './steps.ts'

/** Also run by `npm run test:cli`, so it is a script that works. */
export const EXAMPLE = `const [W, H, T, DOOR, AT] = [4000, 3000, 200, 900, 500]
const wall = (x, y, w, h) => {
  d.rect(x, y, w, h, { layer: '0' })
  d.hatch([[x, y], [x + w, y], [x + w, y + h], [x, y + h]], { layer: '0', pattern: 'SOLID' })
}
const door = (x, y, width) => {
  d.rect(x, y, 40, width, { layer: '0' })
  d.arc(x, y, width, 0, 90, { layer: '0' })
}
wall(-T, H, W + 2 * T, T)
wall(-T, 0, T, H)
wall(W, 0, T, H)
wall(-T, -T, T + AT, T)
wall(AT + DOOR, -T, W + T - AT - DOOR, T)
door(AT, 0, DOOR)
d.text(W / 2, H / 2, 'ROOM', { layer: '0', height: 200, justify: 'MC' })
d.linearDim([0, 0], [W, 0], { layer: '0', axis: 'x', offset: -T - 800 })
if (AT + DOOR > W) throw new Error('The door does not fit in the wall.')`

export const DRAW = `Draws new objects in the drawing that is open, with a JavaScript program. You write "code" that draws on "d", and the engine works out the maths, so use loops and functions instead of working out coordinates yourself. The person sees the objects appear, as a draft. Nothing is in their drawing until they press Keep, and they can also stop or undo it. Use it only when they ask you to draw or add something. A question about the drawing never draws.
The calls on "d", the rules and an example are in your instructions, under "Drawing with draw". Follow them for every script.
The answer says how many objects were drawn, and why others were not.`

export const DRAWING = `Drawing with draw
You can only add. You cannot move, change or delete what is there, also not your own objects, so be right the first time: use "look" and "ask" for the unit, the layers and free space before you call this.
"d" is a new, empty drawing in the unit of the open one, and "doc" is the open drawing, only to read, as in "ask". Each script starts again with an empty "d" and none of the variables of the one before, so give it all it needs. Call "return" or nothing at the end: the drawing comes out by itself. Do not save: functions that write files change nothing in the drawing. Layers cannot be made or changed.
Draw in several scripts, so the person sees the first lines early: first walls and openings, then furniture, then names and dimensions. At most ${MAX_STEPS} objects for one request, and so also in one script. For more, the page asks the person by itself.

The calls, with points as [x, y] in the unit of the drawing and angles in degrees, against the clock, with 0 to the right. opts always takes layer:
d.line(x1, y1, x2, y2, opts)  or  d.line([x1, y1], [x2, y2], opts)
d.rect(x, y, width, height, opts)    d.centeredRect(cx, cy, width, height, opts)
d.polyline(points, { layer, closed, bulges })    one bulge for each point: 0 is straight, 1 half a circle, 0.414 a quarter
d.circle(cx, cy, r, opts)    d.arc(cx, cy, r, startDeg, endDeg, opts)    runs against the clock from the start
d.ellipse(center, rx, ry, { layer, rotationDeg })    whole ellipses only
d.text(x, y, value, { layer, height, justify, rotation })    one line; justify: BL, BC, BR, ML, MC, MR, TL, TC, TR
d.mtext(x, y, value, { layer, height, width })    several lines, not turned
d.hatch(points, { layer, pattern, pattern_scale, pattern_angle, holes, bulges })    holes is a list of point lists
d.linearDim(p1, p2, { layer, axis, offset, style })    axis "x" is the horizontal size and "y" the vertical one. The line is at p1.y + offset for "x" and p1.x + offset for "y"
d.alignedDim(p1, p2, { layer, offset, style })    the real distance. A positive offset is to the left, going from p1 to p2
A dimension can take dim_line_point, a point on its line, instead of offset. Its number comes by itself.
Nothing else is drawn: no blocks, inserts, tables, splines, fillet, trim, offset, mirror, array or autoLayoutLabels. Own colours and line types are left out, so choose the layer.

Draw as a professional in that field would, with the detail that makes each thing easy to recognise, and in the style that the drawing has already.
- Use layers that the drawing has. Walls go on its wall layer, doors on its door layer, sizes on its dimension layer. Without a fitting one, use "0".
- Write functions for what repeats, such as a wall, a door, a window or a piece of furniture, and work out positions from the sizes of the rooms.
- Check in the script before it ends: areas, that nothing overlaps, and that each door swings free. Throw an error when a check fails: then nothing of that script is drawn.
- A swing is an arc of 90 degrees with its center in the hinge, from the end of the leaf to the other side of the opening.

Example, for a room with a door, on layer "0":
${EXAMPLE}

${BUILDINGS}`

export const DRAW_INPUT = {
  type: 'object',
  properties: {
    title: { type: 'string', description: 'What you draw, for the person, in two to six words in the language of the question. Such as "Room with a door".' },
    code: { type: 'string', description: 'The JavaScript that draws on "d".' },
  },
  required: ['title', 'code'],
  additionalProperties: false,
}
