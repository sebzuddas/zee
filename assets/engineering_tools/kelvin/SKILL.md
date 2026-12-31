# Electrical CAD

For KiCad schematics and boards (`.kicad_sch`, `.kicad_pcb`). A project has one schematic, which
can have several sheets, and one board. They are one design here.

Positions and lengths are whole nanometres: 1 mm is 1000000, and 1 mil is 25400. The y axis
points down.

## Order of work
1. Read the requirements that matter for the task with `read_notes`.
2. Run `summary` for the documents, then `components` or `items` for what is in them. `nets`
   lists the nets of the board.
   Name the document in commands that have a `document` argument.
3. Look up a command with `find_commands` before you use it for the first time.
4. Run a few commands at a time with `run_commands`. They run in order, and the first one that
   fails stops the rest.
5. Run `check`, and compare with the problems that were there before.

## Traps
- Schematic positions are multiples of 100 nm, and pins only connect on the grid of the sheet.
  Keep to 1.27 mm (1270000).
- Moving a symbol or footprint does not move its wires or tracks.
- The board does not follow the schematic by itself. `board_update_from_schematic` does that.
- Items are named by `id`, which is a UUID. References such as `R1` can change.

## Pictures and long work
- `picture` shows a sheet or the board. `view` is `board`, `schematic`, or the page number of a
  sheet. Text is only readable in a small `region`.
- Routing a board can take minutes. Run `board_autoroute` with `start_job`.

## Checks before you say it is done
- `check` finds no new errors.
- Every new connection is in the net that you meant. Read it back with
  `schematic_net_navigator` or, on the board, `nets`.

Do not save unless the person wants it. Zee asks them.
