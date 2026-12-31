# Heat Transfer

For quick estimates (`.heat`), such as whether a chip needs a heat sink.

## Order of work
1. Read the requirements that matter for the task with `read_notes`.
2. Run `read_study`. It gives all values by section, with the results below them. With a `section`,
   it also gives what each choice can be.
3. Change values with `set_values`, several at once. The reply has the new results.
4. Run `check` for the warnings.
5. Use `read_plot` when you need the numbers of a curve.
6. Choose `What` in Estimate first, because the other sections follow from it. `tune` finds the
   smallest heat sink or the slowest fan for a chip.

## Traps
- Cooling by air is uncertain. Give the person the likely range from the results, not one number.
- `Alone in Still Air` and `Junction to Case` come from the data sheet of the chip. Do not guess them
  without saying so.
- A closed box is much warmer than still air in a room. Choose what is true in `Cooled By`.

## Checks before you say it is done
- The high end of the likely range is below the limit.
- The warnings are read, such as which way the fins have to stand.

Do not save unless the person wants it. Zee asks them.
