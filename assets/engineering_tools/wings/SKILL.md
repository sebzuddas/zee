# Wing Design

For wings and hydrofoils (`.wing`): quick calculations, and wind tunnels that the person watches.

## Order of work
1. Read the requirements that matter for the task with `read_notes`.
2. Run `read_study`. It gives all values by section, with the results below them. With a `section`,
   it also gives what each choice can be.
3. Change values with `set_values`, several at once. The reply has the new results.
4. Run `check` for the warnings.
5. Use `read_plot` when you need the numbers of a curve.
6. Set the Fluid and the speed first. Use `compare` before a change, to see both in the results.

## Traps
- `Weight to Carry` finds the angle that carries it. The typed angle does not count then.
- A Reynolds number below 100000 makes the results a guess. The warnings say so.
- The moving wind tunnels are pictures. Take numbers from the results, not from them.
- These are methods for early design. Say so when a result decides about safety.

## Checks before you say it is done
- The angle is well below the stall, which the results of Aerofoil give.
- With a centre of gravity, the wing is stable or the person knows that it is not.

Do not save unless the person wants it. Zee asks them.
