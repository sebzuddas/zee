# Zee's agent server

Zee runs one MCP server while it is open. Agents in the Agent panel are connected to it without any setup.

## Connect an agent outside Zee

Start Zee's program with `--agent-server`. It connects the agent to the Zee that is running:

```
claude mcp add zee -- /path/to/zed --agent-server
codex mcp add zee -- /path/to/zed --agent-server
```

If that Zee was started with `--user-data-dir`, give the same option here.

- The agent works on the project that its own folder is in. That project has to be open in Zee.
- Zee's questions appear in the window of the project, with the name of the agent. Closing a question refuses it.
- Zee writes the address of the server to `zee_agent_server.json` in its data folder, which only the same user can read. The address changes each time Zee starts.
- Each call of `run_commands` or `start_job` is one step for `undo`.

## What agents can work with

Agents can use every engineering workbench: Electrical and Mechanical CAD, Electronics and Mechanism Simulation, Control, Wing, and Propeller Design, and Heat Transfer. `create_design` makes a new empty file for any of them. It asks like a save does, so **Always Allow** for a type of file covers both, and it never replaces a file.

To simulate a circuit, an agent uses Electronics Simulation. KiCad files in Electrical CAD are for the schematic and the board.

## Point something out to an agent

Right-click a face, a resistor, a link, or anything else that is selected, and choose **Add to Agent**. The shortcut is Cmd->. The item appears by name in the text box of the Agent panel, and it can be deleted there like text. Several selected items are added together.

With the message, the agent gets the file, the measurements with their units, and what the commands of the workbench need to name the item. A click on the name, also in a message that was sent, opens the design and selects the item again. If the item is gone, Zee says so.

A wing, a propeller, a heat study, or a controller is added as a whole. Agents outside Zee do not get these items, because they have no text box in Zee. In a terminal of the Agent panel, the details are pasted as text.

## Project notes

`zee-notes.md` in the top folder of the project, beside its `.zee` file, holds the goals (`G-1`), requirements (`R-1`), decisions (`D-1`), and what must not change (`F-1`). It is ordinary text, so you can write in it yourself: a note starts with a line such as `### R-1: It carries 50 N`, and lines such as `- Design: plate.sc` right below belong to it. Zee leaves all other text alone.

Agents read it with `read_notes` and write with `write_note`. Zee asks you before they add, change, or remove a requirement or something that must not change. Opening a design tells the agent which of these belong to it. A removed note keeps its name, so that the name never means something else. While you have unsaved changes in the file, agents cannot write to it.

## Hold agents to a decision

Click a decision in the small timeline, in the middle of the status bar, and choose **Hold**. **Release** takes it back. The **Held** button of the wide timeline lists every held decision.

- Every agent is told about held decisions, also in later conversations, and cannot change them in the notes.
- If the agent gave the decision a measure, Zee reads that number before and after the commands of each call or job. If a change breaks the decision, Zee asks you. Refuse, and it undoes that change and tells the agent to stop.
- A decision without a measure depends on the agent keeping to it.
- Zee keeps its own copy in your settings. Editing the notes does not release a decision.

Zee does not check changes that you make yourself, or that an agent makes to a file without Zee.

## See what agents did

A small timeline is always in the middle of the status bar, with the newest on the right. Scroll it sideways to go back; it has about the last 200 elements. The marker at its right, or **View > Agent Timeline**, opens the wide one above the status bar. It takes the full width, like the terminal, unless **Bottom Dock Layout** in the settings says otherwise. It shows decisions, commands, checks, saves, undone steps, and the answers to Zee's questions for the open project, with the newest on the right. Click an element for its details. **Go to Design** and **Go to Requirement** there lead to what a decision is about, and an explanation appears when the pointer rests on a button or a label. Click a file name to go to that file: designs that agents create, and what their commands export. Zee does not know about files that an agent writes with its own tools. **Add to Agent**, there or at the top of the timeline, puts it in the message to the agent. The steps are what Zee recorded, and the decisions are what the agent said. The record is `agent_activity.jsonl` in the data folder. At 10 MB it is set aside, and only one older record is kept.

## Add a tool to a project

A tool is a folder in the project, `zee-tools/<name>/`, with at least three files:

| File | Content |
|---|---|
| `tool.toml` | What the tool is, which files it opens, and what its commands may do |
| `SKILL.md` | How an agent works with it: the order of work, units, traps, and checks |
| The program | An MCP server over standard input and output |

`crates/engineering_agent/fixtures/counter` is a complete example.

```toml
title = "Counter"
program = "counter.py"      # in this folder, and executable
extensions = ["count"]      # files that no workbench opens
purpose = "Counts things."

[commands]                  # patterns; `*` stands for any text
read = ["get"]
edit = ["add"]
```

`gaps = ["..."]` before `[commands]` tells agents what the tool cannot do for them. It is optional here, and the tools that come with Zee must have it.

The classes are `read`, `edit`, `export`, `write`, `outside`, and `refused`. Agents run `read` and `edit` freely. Everything else asks, and so does a command that no class names, unless the program marks it as read-only.

Zee needs five MCP tools from the program. Agents cannot call them as commands:

| Tool | Arguments | Result |
|---|---|---|
| `open` | `path` | Reads the file, also again |
| `state` | none | `revision`, which rises with every change, and `undo`, `redo` (how many steps), `is_modified`, `is_changed_on_disk` |
| `save` | none | Writes the file |
| `undo`, `redo` | none | One step |

Every other tool of the program is a command.

Before the program runs for the first time, Zee asks. The answer holds until something in the folder of the tool changes. What a compiler leaves in `target` does not count, except the program itself. The folder cannot contain links.

**The program is not confined yet.** It runs with the user's own access to files, programs, and the network, and the classes above are what the tool says about itself. Read a tool before you allow it. The answers are listed in the settings under **Engineering > What Agents May Do**, where they can be taken back.

Such a tool has no tab in Zee yet, only agents work with it. Zee asks about its unsaved changes when the window closes, but it has no recovery copies after a crash.
