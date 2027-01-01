# Zee development

Zee is a Zed fork. See Zed's [macOS build guide](../../docs/src/development/macos.md) for the general prerequisites. These notes cover what differs for Zee and were carried over from the earlier iee project.

## Build and run on macOS

With rustup, CMake, and the Xcode Command Line Tools installed, run from the repository root:

```sh
script/zee run spec/examples/programming-project
```

This builds Zee, builds the pinned Kelvin, the simulators, the studies program, and the systems program and downloads the pinned SolidCraft if they are missing, and starts Zee with its own profile in `target/zee-profile`, so an installed Zed keeps its settings. `script/zee build` only builds.

Always build through this script. Cargo rebuilds the dependencies whenever build settings change, and the script keeps them fixed:

- `runtime_shaders` avoids the Metal compiler, which only full Xcode provides.
- `DOCS_RS` stays unset. A docs build embeds placeholder shaders and cannot open a window.
- Incremental compilation stays on, and debug information stays off.

Measured on an M1 with 16 GB of memory:

| Build | Time |
|---|---|
| Full build of Zee | about 8 minutes |
| Zee after an edit to `workspace`, plus two new crates | 107 to 185 seconds |

`target` grows past 50 GB with tests included.

## Test the workbench code

```sh
script/zee test -p engineering_materials -p engineering_heat -p engineering_engine -p engineering_workbench -p electrical_workbench -p mechanical_workbench -p circuit_workbench -p mechanism_workbench -p study_workbench -p systems_workbench -p project_tasks -p task_agents
script/zee test -p workspace -p project -p project_panel -p file_finder --lib --test integration
```

The first command includes tests that run the real engines. Without `ZEE_KELVIN`, `ZEE_SOLIDCRAFT`, `ZEE_CIRCUITJS`, `ZEE_MECHANISM`, `ZEE_STUDIES`, and `ZEE_SYSTEMS`, which the script sets, those tests are skipped.

## Add a workbench

`engineering_workbench` has everything around a canvas and names no engine. A new tool needs an `EngineAdapter` in `engineering_engine`, a crate with a `WorkbenchCanvas`, and a `WorkbenchKind` in `workspace`. `mechanical_workbench` is the smallest example. Canvases with three dimensions share the camera in `camera.rs` and the Metal code in `depth_canvas.rs`; their native view lies beneath the interface, so it cannot be inside something that scrolls. `engineering_materials` holds the shared materials and has no interface; its `library.json` gives every value with its source and license, so add a value only together with them. `engineering_heat` has the formulas for cooling and the solver for boards, without an interface; the studies program and `electrical_workbench` share it, so rebuild the program with `tooling/studies/build` after a change to it. A tool that is only values, charts, and exports needs no new crate: see the studies program below.

**Record what agents can do.** Whenever you add an engine or change one, or consider it, check whether the agent server is complete for it (ENG-10): can an agent do everything that a person can? Give the tool a folder in `assets/engineering_tools`, with a permission for every command, and list in `gaps` of its `tool.toml` what only a person can do. Leave the list empty if nothing is missing. A test fails without it.

## Project files

A `.zee` file at the root of a folder is a project. It is TOML, and Zee reads it in `crates/project_panel/src/designs.rs`:

```toml
name = "Boat"

[[design]]
name = "Drive"
files = ["drive.circuit", "electronics/drive.kicad_pcb"]
quantity = 2
```

Paths start at the folder of the project file. A listed file goes to its design. Zee groups the others by name: the files of one KiCad project, files with the same name in nearby folders, and exports beside their source. Zee changes the file only when a person moves a file to a design, renames one, or sets how many of a design one product has.

`project_bill.rs` in `engineering_workbench` lists the parts of all designs. One headless SolidCraft reads the .sc files one after another, and Kelvin lists the parts of each schematic. SolidCraft shows a linked file as one part, so Zee follows the links itself.

## Kelvin

Electrical CAD runs [Kelvin](https://github.com/hridaya423/kelvin) as a separate process. `tooling/kelvin/build` checks out a pinned release in `~/Library/Caches/zee-tooling`, applies the patches in `tooling/kelvin/patches`, and builds it there. It does nothing when the result is current. To use another build, set `ZEE_KELVIN` to its path.

The patch adds `kelvin mcp --full-tools --host`, which gives Zee what a person needs and an agent must not have: saving unfinished work, recovery copies, the shapes to draw, and the shapes of an item before it is placed and of a track while it is routed. To change it, edit the checkout, then write the patch again from there:

```sh
git add --all && git diff --cached --binary > /path/to/zee/tooling/kelvin/patches/0001-host-mode.patch
```

Kelvin rewrites the KiCad library tables that it reads. Zee therefore copies the tables of KiCad 10 to `engines/kelvin-settings` in its data folder whenever Kelvin starts, and points Kelvin there with `KICAD_CONFIG_HOME`. KiCad's own settings are never changed.

Some of Kelvin's own `replay`, `mcp`, and `sim_worker` tests fail in this checkout with and without the patch.

## SolidCraft

Mechanical CAD runs the official release of [SolidCraft](https://github.com/tangency-labs/solidcraft) without a patch. `tooling/solidcraft/fetch` downloads the pinned version and checks its hash. To use another one, set `ZEE_SOLIDCRAFT` to its path. Without its own window SolidCraft keeps no recovery copies, so unsaved work is lost when its process ends unexpectedly.

`layout.rs` in `mechanical_workbench` says which commands have a tool, in which menu, and what a person picks or types first. The engine's own description adds the further options. After a change to the layout or to the pinned version, run `ZEE_UPDATE_COVERAGE=1 script/zee test -p mechanical_workbench test_the_tools_fit_the_engine`: it fails if a command or a parameter no longer exists, and writes [what is still missing](solidcraft-coverage.md).

Drawings are in `sheet.rs`, which reads the engine's `drawing.scene` into shapes in millimetres on paper, and `sheet_view.rs`, which has the tools and the panel. The engine lays out the sheet, so that the exported files match what Zee shows. While a drawing is open, the engine's undo covers that drawing only.

## Simulator kit

`tooling/simulator_kit` is the library that Zee's own simulators share: the loop that reads requests and copies unsaved work, the description of commands for agents, values by their names, and runs for a simulated time.

A canvas and an agent use one process. The canvas sends mouse input and row numbers, and an agent sends the commands that `commands` lists, which use the same code underneath. Each change of an agent is one step to undo, and an error leaves nothing behind. `problems` is what `check` shows an agent.

`advance` runs for simulated seconds in slices of 40 ms. A reply with `is_done: false` asks for `advance_on`, and in between the canvas gets its frames. Only the simulation decides how long a step is, so the result does not depend on the slices. A run ends when the person runs or changes the design, and a second run is refused while one is going on.

Each simulator has a tool folder in `assets/engineering_tools`. A new command needs an entry in its `tool.toml`, or a test fails.

## Circuit simulator

Electronics Simulation runs `zee-circuit`, a small program in `tooling/circuitjs` around a pinned revision of [circuitjs-rs](https://github.com/xVanTuring/circuitjs-rs), the Rust port of Falstad's simulator. `tooling/circuitjs/build` tests it and builds it in `~/Library/Caches/zee-tooling`, and does nothing when the result is current. To use another build, set `ZEE_CIRCUITJS` to its path.

The program reads one JSON-RPC request per line. Unlike the other engines it has no scene to load: the canvas asks for a `frame`, which sends the mouse input since the last one, lets the circuit run for the time that passed, and returns what to draw. A hidden tab asks for no frames, so its circuit waits. Circuits are saved as `.circuit` files in the text format of CircuitJS1.

Unsaved work is copied to `circuit_recovery` in Zee's data folder while it changes, and offered again after a crash.

A rectifier with a 1 kHz source, 1 kΩ, and 1 µF gave the same highest, lowest, and average voltage as ngspice within 0.04% at a time step of 1 µs, and within 0.3% at 5 µs.

**Apply to Schematic** never changes the circuit or an existing KiCad file. `schematic.rs` plans the symbols, wires, and names from the simulator's `netlist` reply, and `apply.rs` lets Kelvin draw that plan in a temporary folder. It compares the netlist that Kelvin exports with the plan, and copies the project to its place only when the same pins are connected. The pin positions of the KiCad symbols are written down in `schematic.rs`, so a new symbol needs its pins there, including supply pins that the simulated part does not have.

On 2026-12-28, 296 of Falstad's 330 example circuits became a schematic that way and opened in KiCad 10. The other 34 have no part with a matching symbol.

## Mechanism simulator

Mechanism Simulation runs `zee-mechanism`, a program in `tooling/mechanism` around [Rapier](https://rapier.rs/). `tooling/mechanism/build` tests it and builds it like the circuit simulator, and `ZEE_MECHANISM` names another build. It answers the same kind of requests, but the canvas keeps the view itself and sends positions in millimetres with y up. Mechanisms are saved as `.mechanism` files, which are JSON. Unsaved work is copied to `mechanism_recovery` in Zee's data folder.

`solver.rs` places the links exactly for the paths, the limits of the motor, and moves by hand. Rapier does the motion with forces, in 16,000 steps per second with one solver round each. More rounds with fewer steps were less accurate, and springs gained energy.

What the two simulators share on the side of Zee is in `engineering_workbench`: `live.rs` asks for frames and shows values and sliders, `scope.rs` draws the plots, and `apply.rs` is the card that turns a design into one for another workbench.

`hinge.rs` measures the angle of a joint and its limits: from a level line on the ground, and otherwise from the first link to the second. The solver, the simulation, and the drawing all use that angle.

**Apply to 3D** never changes the mechanism. `solid.rs` plans a plate for each link, as thick as the link says, and puts the links in layers, so that no link hits another link or pin in any position of the turn. Gear wheels, cams, and rollers get layers of their own, and a hub joins each one to its link. Ring gears and wheels on the ground are rings and posts of the parts that hold them. `apply.rs` lets SolidCraft build that plan in a temporary folder and copies the file to its place when the joints fit together. A test turns the motor joint of such a file and compares every joint with the 2D positions.

`mesh.rs` holds the shapes of gear teeth, racks, and cams. A cam that a person draws is a curve of the fifth degree through the points, so that the follower's acceleration never jumps. In the simulation, teeth and rollers push on each other with stiff springs, and friction adds solver rounds only where a joint has it.

`motion.rs` turns the curve of a motor with limits into its angle, and slows the whole motion down until it meets the largest acceleration.

## Studies

Control Design, Wing Design, Propeller Design, and Heat Transfer run `zee-studies`, a program in `tooling/studies` without other engines behind it. `tooling/studies/build` tests it and builds it, and `ZEE_STUDIES` names another build. It opens `.control`, `.wing`, `.propeller`, and `.heat` files, which are JSON and only need `{"version": 1}`; the extension chooses the kind.

A study is a `Subject` in `document.rs`: a list of fields, and what follows from them. The frame carries the sections, sliders, charts, and warnings ready to show, so a new value or chart needs no change in Zee. `plots()` names the charts and the layouts, and the file keeps which are shown. A chart can have handles: Zee sends `drag` with the chart, the handle, and the place, and `is_first` starts a new step to undo. On the side of Zee, `study_workbench` draws them all with one canvas, and `engineering_workbench/src/chart.rs` draws the charts. `table` returns one chart as CSV. What wings and propellers share, such as test conditions, sweeps, comparisons, and imported aerofoils, is in `flow/study.rs`.

- `control`: the plants, both controllers, the simulation, and the exports. Its tests compile the exported C and run the exported Python, so they need `cc` and `python3`.
  `formula.rs` reads transfer functions, `linear.rs` has poles, zeros, and blocks, `plots.rs` draws the charts of the loop, and `optimise.rs` searches. Everything works on factored poles and zeros (`Zpk`), because the coefficients of long polynomials lose their digits.
- `flow`: `section.rs` for aerofoils, `wing.rs`, `propeller.rs`, `marine.rs` for the Wageningen B-series, and `tunnel.rs` for the picture. The numbers never come from the picture. The constants for stall and friction were fitted to measurements by NACA, so changing them needs a new comparison.
  `space.rs` is the tunnel with three dimensions. `space/flow.metal` moves the fluid, `space/card.rs` keeps the graphics card busy with short batches, and `space/probe.rs` reads one point. Its tests run on the graphics card for about a minute. Plain relaxation is used on purpose: the regularised kind let sideways waves grow in an empty tunnel.

Exports reply with files, or with commands for SolidCraft. Zee writes files only when none of the names is taken, and copies a part to its place when it is complete.

## Drive the interface from a script

[`drive-macos-ui.swift`](../../script/drive-macos-ui.swift) lists Zed windows and sends clicks, keys, and text to one of them. Your terminal needs Accessibility permission.

```sh
swift script/drive-macos-ui.swift windows
swift script/drive-macos-ui.swift raise PID click X Y text "hello"
```

## Systems engineering

A `.sysml` file with the system model opens in `zee-systems`, a program in `tooling/systems`. `tooling/systems/build` tests it and builds it, and `ZEE_SYSTEMS` names another build. An empty file is a valid new model. The documents, the layout, the results, and the proposals are in a folder beside the model, for example `bracket.system` for `bracket.sysml`.

`files.rs` holds the texts of all these files, and one history covers them. `model.rs` reads the SysML with sysml-v2-rs and writes edits as text, because the library cannot add or change items. `draft.rs` makes a change: it reads the model again after each edit and refuses the change if anything else in the model differs, so an edit can never damage what it was not meant for. `page.rs` reads and writes the blocks of the documents. `system.rs` answers the requests; only what `commands()` lists is offered to agents, who can propose needs and requirements but not change them. `evidence.rs` keeps `results.toml`: links to designs, results of checks, and validated stages, each with a hash of what it was about, so that it can say what changed since. The commands that decide something, such as `record_result` and `validate`, are for people only and are not in `commands()`.

The standard library of SysML is under the EPL-2.0 and cannot be built into Zee, so do not add `sysmlv2-stdlib` or a crate that depends on it. The build script installs its files beside the program with their license. For `cargo test` in the folder, `ZEE_SYSML_LIBRARY` names a folder with them; `ZEE_SYSML_EXAMPLES` names a copy of the official SysML v2 release, to edit all of its examples as well.

On the side of Zee, `systems_workbench` shows it all. `systems_canvas.rs` owns the one text that is being typed and turns it into a command. `document.rs` shows a document as blocks, `table.rs` the needs and requirements, `diagram.rs` the diagrams, and `details.rs` the panel. A view never keeps a change to itself: it sends a command and shows the model that comes back.

Other workbenches reach requirements through `RequirementKeeper` in `engineering_workbench`, which `link.rs` fills in. A canvas gives each selected item a `reference`, to find it again, and a `Reading`, the command that measures it. Both have to survive a change of size, because that is what a check is for: Mechanical CAD uses the engine's names for faces and edges, and `find_named` in the SolidCraft adapter looks up where they are before it measures.

`diagram.rs` arranges a diagram anew each time from the model and from the places in `layout.toml`, which has only the boxes that a person moved. A new kind of diagram is a `DiagramKind` in both programs, with its own arrangement in `Arranged::new`. Zee arranges the boxes itself: `elkrs`, which the SysML engine uses, is a port of ELK, whose license is the EPL-2.0.

Reading the library takes about 0.2 seconds, so a thread has it ready before the next edit. An edit of a small model then takes about 0.03 seconds, and of one with 1,000 requirements about 0.4 seconds.

## Tasks

`project_tasks` is the Tasks workbench. It is not called `tasks`, because Zed has crates for running commands with names like that. `task_store.rs` owns the tasks of a project and everything that changes them. It reads a file again right before it writes it, merges what something else changed in other fields, and refuses if the same field changed. `task_file.rs` changes only the lines of a file that differ, so that unknown fields and comments stay. Keep it that way: Backlog.md and people edit the same files.

`comments.rs` finds `TODO` and `FIXME`. It looks for the words first and parses only the files that have them, because a project can have thousands. Files that git ignores are left out.

The work breakdown structure belongs to the system model, so `zee-systems` keeps it, in `breakdown.rs`. Other workbenches add tasks through `TaskKeeper` in `engineering_workbench`. A canvas says with `whole_part` which part the selection belongs to.

`task_agents` brings agents to the tasks. It is a crate of its own, so that `project_tasks` works without agents and only knows the hook `TaskAgents` and the state in `runs.rs`. `git_work.rs` is all that touches git, `watcher.rs` follows the conversations and commits after each turn, `queue.rs` starts the next task, `accept.rs` looks for what is in the way and merges, and `review.rs` is the page with the changes. Folders, conversations, and the queue belong to one computer, so they are in the database of Zee and not in the files of the tasks. `TaskFolders` in `engineering_workbench` tells the rules for agents which folders belong to tasks.

Look up workspaces through the `MultiWorkspace` entity, not through its window handle: a handle cannot be read while its window is being updated, and the lookup then finds nothing without an error.
