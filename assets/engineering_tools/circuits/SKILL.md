# Electronics Simulation

For circuits (`.circuit`) that run while the person watches: current flows, and scopes show signals.
They are not KiCad files.

Coordinates are on a grid of 16, with y down. Values are in SI units and take prefixes, such as
`4.7k` or `10u`.

## Order of work
1. Read the requirements that matter for the task with `read_notes`. Calculate the values that you expect.
2. For a new circuit, use `create_design`.
3. Run `list_part_kinds` for the exact names of parts.
4. Place all parts and wires with one `add_parts`, so that one undo takes them back.
5. Run `check`, then `advance` with what you want to measure, and compare it with your calculation.

This is a 9 V source with two resistors that divide its voltage:

```json
{"command": "add_parts", "arguments": {"parts": [
  {"kind": "Voltage Source", "from": [0, 256], "to": [0, 0], "values": {"Voltage": 9}},
  {"kind": "Wire", "from": [0, 0], "to": [192, 0]},
  {"kind": "Resistor", "from": [192, 0], "to": [192, 128], "values": {"Resistance": "1k"}},
  {"kind": "Resistor", "from": [192, 128], "to": [192, 256], "values": {"Resistance": "2k"}},
  {"kind": "Wire", "from": [192, 256], "to": [0, 256]},
  {"kind": "Ground", "from": [0, 256]}
]}}
```

## Traps
- Pins only connect where they are at the same point. A wire that passes over a pin does not
  connect to it: end the wire there and start another.
- Every circuit needs a Ground.
- A voltage source goes from its negative pin to its positive one.
- Parts have numbers, which change when a part before them is removed. Read them again.
- The time step has to be a small part of the fastest change. If a result looks wrong, make the
  step ten times smaller and compare.

## Running
- `advance` runs for simulated seconds, 5 without a number, and then holds the circuit. Most
  electronics settles in milliseconds, so give `seconds`.
- Use `from_start` to see how a circuit starts.
- Run it with `start_job` if it takes more than a few seconds.
- `reset` lets the circuit run for the person again.

## Checks before you say it is done
- `check` finds nothing.
- The measured values agree with your calculation. Tell the person both.

Do not save unless the person wants it. Zee asks them.
