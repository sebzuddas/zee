# Mechanism Simulation

For flat mechanisms (`.mechanism`) that move while the person watches.

Positions and lengths are millimetres with y up, angles are degrees counterclockwise, and speeds of
motors are rpm. Gravity pulls along -y.

## Order of work
1. Read the requirements that matter for the task with `read_notes`. Work out the lengths, and whether it can turn all
   the way: in a four-bar linkage, the shortest and longest link together have to be shorter than the
   other two.
2. For a new mechanism, use `create_design`.
3. Build it with one `add_parts`, and give joints and links names.
4. Run `check`, then `advance` with what you want to measure.

This is a crank that turns a rocker:

```json
{"command": "add_parts", "arguments": {
  "joints": [
    {"name": "A", "at": [0, 0], "values": {"Ground": "Fixed"}},
    {"name": "B", "at": [0, 30]},
    {"name": "C", "at": [80, 70]},
    {"name": "D", "at": [100, 0], "values": {"Ground": "Fixed"}}
  ],
  "links": [
    {"name": "Crank", "joints": ["A", "B"]},
    {"name": "Coupler", "joints": ["B", "C"]},
    {"name": "Rocker", "joints": ["C", "D"]}
  ],
  "motors": [{"joint": "A", "speed": 60}]
}}
```

## Traps
- A joint is free until its `Ground` value is `Fixed` or `Slider`.
- Changing a length moves joints. Read their positions again.
- Links pass through each other. Nothing collides.
- With a constant motor speed, the torque is what the motor needs, not a limit.

## Running
- `advance` runs for simulated seconds, 5 without a number, and then holds the mechanism. Watch
  whole turns: at 60 rpm, one takes a second.
- Use `from_start` to begin at the drawn positions.
- Run it with `start_job` if it takes more than a few seconds.

## Checks before you say it is done
- `check` finds nothing, and `is_complete` is true for a run over a whole turn.
- The range of motion and the forces are what the task needs.

Solid parts come from **Apply to 3D**, which the person uses.

Do not save unless the person wants it. Zee asks them.
