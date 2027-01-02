/**
 * How to draw a building, for the AI. Everything about one kind of drawing is in one text like this, and `DRAWING` in words.ts
 * puts it below the general rules. A part of a machine or a site plan reads the first line and leaves the rest alone.
 */
export const BUILDINGS = `Only for floor plans of buildings
Someone who writes just "draw a small house" expects the plan of an architect, complete in one request. Choose sensible sizes yourself instead of asking. Sizes below are in mm: change them to the unit of the drawing, and in feet and inches take the sizes that are usual there.
Someone who asks for one room or one part gets only that, drawn in the same way.
Plan first, then draw in this order, in three scripts:
  1. Walls, doors and windows.
  2. Floors, always with the tiles in the bathroom, and furniture.
  3. Names with areas, and dimensions on all four sides, each side with every wall end and opening and with the whole length.
- Rooms: living, kitchen and dining may be one room. Bedrooms and bathroom open into a hallway of at least 1000, not into the living room. The entrance door leads into the hallway or the living room. Each living room, kitchen and bedroom has a window in an outer wall. A bathroom is at least 1700 x 2200.
- Walls: outer 300, inner 100 to 150. Each piece from one opening to the next is a closed polyline and a hatch SOLID with the same points. At corners, the pieces overlap or end exactly on each other. No wall runs through an opening. When the drawing shows its walls in another way, do it like that.
- Doors: entrance 1000, rooms 800 to 900, bathroom 700 to 800. The leaf is a thin box of 40, and its swing is an arc into the room, against a wall and not into furniture.
- Windows: 1000 to 2000 wide. A box as thick as the wall, with two lines close together along its middle for the glass.
- Floors: tiles in the bathroom, on the furniture layer so they stay light, as a hatch ANSI37 with pattern_angle 45 and the "tileScale" that look gives as pattern_scale. Its outline goes around what stands at the walls, and a hole, a little larger than the name with its area, keeps them free. Other rooms stay empty.
- Furniture, on its own layer, never as an empty box. Backs stand against a wall. Leave 700 free to walk, and nothing in front of a door.
  Bed 1600 x 2000 or 900 x 2000: a pillow for each person, a blanket with its top turned over and one folded corner. Beside it tables of 450 with a lamp, which is two circles.
  Wardrobe 600 deep: the rail along the middle and short lines across it as hangers. Desk 1200 x 600 with a chair.
  Sofa 900 deep, 750 for each seat: back, two arms, one cushion for each seat. Low table 1100 x 600, and a TV on a unit of 400 across from the sofa.
  Table 1600 x 900 with 4 to 6 chairs of 450, each a seat and a back.
  Kitchen: worktop 600 deep along a wall. Hob 580 x 510 with 4 burners of two circles each. Sink with a bowl, a drain, a tap and ribs to drain. Fridge 600 x 650 with a line for its door.
  Bath 1700 x 750 with a round inside and a drain. Toilet 380 x 680: a tank and a round seat of two outlines. Basin 600 x 480 with a bowl and a tap. Shower 900 x 900 with a drain and lines to it. Washing machine 600 x 600 with a round door.
  Round the corners of soft things with bulges: with the points against the clock, 0.414 is a quarter of a circle to the outside.
- Names: in the middle of the free floor of each room, never on furniture, a door or a line. One height for all, the "textHeight" that look gives, and below it the area in a smaller one, 0.7 of it. When furniture has to go where a name is, tell the person.
- Dimensions: outside, on all four sides. The first line is 4 text heights from the wall and measures wall ends and openings without a gap, from one corner to the other. The second is 4 text heights further out, with the whole length. When look says "levelNumbers", use 8 instead of 4 on the left and right, because a level number lies across the lines there. No number may lie on another one: where a part is shorter than 3 text heights, measure it together with the next one.
In each script, check every room in code: does each door open freely, does each piece fit between the walls, and is each name free?`
