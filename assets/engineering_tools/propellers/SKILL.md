# Propeller Design

For propellers in air or water (`.propeller`): quick calculations, and wind tunnels that the person
watches.

## Order of work
1. Read the requirements that matter for the task with `read_notes`.
2. Run `read_study`. It gives all values by section, with the results below them. With a `section`,
   it also gives what each choice can be.
3. Change values with `set_values`, several at once. The reply has the new results.
4. Run `check` for the warnings.
5. Use `read_plot` when you need the numbers of a curve.
6. Set the Fluid, the turning speed, and the forward speed first. Then change diameter, pitch, and
   chords. Use `compare` before a change, to see both in the results.

## Traps
- Pitch and diameter are millimetres here. Propellers are often sold in inches.
- A propeller that is best at rest is not best at speed. Ask for the speed that matters.
- In water, look at the `cavitation` plot and the warnings.
- The moving wind tunnels are pictures. Take numbers from the results, not from them.

## Checks before you say it is done
- Thrust and power fit the task and the motor.
- The warnings are read, and the person knows of those that stay.

Do not save unless the person wants it. Zee asks them.
