# Control Design

For controllers (`.control`). The Plant is what is controlled, and Test is what the responses show.

## Order of work
1. Read the requirements that matter for the task with `read_notes`.
2. Run `read_study`. It gives all values by section, with the results below them. With a `section`,
   it also gives what each choice can be.
3. Change values with `set_values`, several at once. The reply has the new results.
4. Run `check` for the warnings.
5. Use `read_plot` when you need the numbers of a curve.
6. Describe the plant first, then its Limits, then Goals. Begin with `tune`, and use
   `find_best_controller` with `use_controller` when goals have to be met.

## Traps
- Choose `Plant` or `Controller` before its other values, because each choice has its own.
- A controller that ignores the limits of the actuator looks better than it is. Set Limits.
- A result for one exact plant can fail on the real one. Keep `Plant Varies by` above zero.
- `export` only gives the texts of the files. Write them with your own tools if the person wants them.
  Predictive control only goes to software.

## Checks before you say it is done
- Every line in the results of Goals has a ✓.
- Phase margin is above 45° and the largest sensitivity below 2, unless the task says otherwise.

Do not save unless the person wants it. Zee asks them.
