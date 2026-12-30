# Mechanical CAD

For solid parts, assemblies, sheet metal, frames, and their 2D drawings (`.sc`, `.step`).
Lengths are millimetres and angles degrees unless you write a unit, as in `"1 in"`.

## Order of work
1. Read the requirements that matter for the task with `read_notes`. Work out the sizes as numbers first.
2. Run `inspect_design`. It lists the bodies with their sizes, the sketches, the parameters,
   and the history (`timeline`). `{"measure": false}` is shorter.
3. Look up a command with `find_commands` before you use it for the first time. Its exact name
   as the search gives its full help.
4. Run a few commands at a time with `run_commands`. They run in order, and the first one that
   fails stops the rest.
5. Check the result with numbers you worked out yourself, then report them.

## Common work
- **Change a size:** `timeline.inspect` the step, then `timeline.edit` with
  `{"feature": "Box1", "set": {...}}`. Change the step that made the shape. Do not add another
  one on top of it.
- **New shape:** `sketch.create` with `{"plane": "XY"}`, `sketch.rectangle.two_point` with
  `{"p0": [0, 0], "p1": [40, 20]}`, `sketch.finish`, then `solid.extrude` with
  `{"distance": 10}`. For plain blocks and rods,
  use `solid.box` and `solid.cylinder`.
- **Holes:** use `solid.hole`, not a circle that is cut out.
- **Sizes that belong together:** make a parameter with `parameters.add` and use its name in
  expressions.

## Traps
- Points on faces and edges are world coordinates `[x, y, z]`, not sketch coordinates.
- Always give a new solid its `operation`: `new`, `join`, or `cut`. Without it, `solid.extrude`
  joins what it touches, but `solid.box` stays a body of its own.
- Finish a sketch before you use it. `sketch.finish` tells how many closed `profiles` it has, and
  with none there is nothing to extrude.
- A step can fail after a change to an earlier one. The reply of `run_commands` names those
  steps. Repair them or undo.

## Decisions about a size
Give `write_note` a `measure`, so that Zee can check the size when the person holds the decision.
This is the top of the first body:

```json
{"command": "inspect_design", "value": "/bodies/0/bbox/max/2", "at_least": 3}
```

## Pictures and long work
- `picture` shows the part from the top, front, right, and in 3D. For one larger picture, give a
  `view`: iso, front, back, top, bottom, left, or right.
- Patterns with hundreds of copies can take a minute. Run those with `start_job`.

## Checks before you say it is done
- `inspect_design`: the expected number of bodies, and every size within 0.01 mm.
- No step of the history has a problem.
- `inspect.holes` for holes, `inspect.thickness` for walls, and `inspect.interference` for
  assemblies.

Do not save unless the person wants it. Zee asks them.
