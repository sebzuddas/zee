# Zee's agent interface: one server for every tool

## Context
Zee has eight engineering workbenches, but an agent in its panel can only edit text files. It can't measure a plate, run a simulation or check a board. This plan lays simple foundations that let any agent (Codex, Claude or Zed's own) use every workbench, and that later let people say "build me a simulator that…".

It covers branch `zee/agent-interface` only, with no new engineering features there. It replaces the old version 1 plan, whose last open milestone was the agent.

**Decided with the user**
- Agents connect to **one MCP server that is part of zee**, through Zed's current agent panel. MCP is the open standard that Codex, Claude and Zed's agent already use to call tools. The server runs inside the zee app, so there is nothing to install or host, and it passes each request on to SolidCraft, Kelvin or a simulator.
- Each workbench has a **short skill**: a text file, read through the same server, that tells the agent how to work with that tool.
- Agents edit freely, but **ask before saving, exporting or running programs**, and before changing requirements. Saves and exports can be allowed **always**, or **always for a file type**.
- Changes appear live, and one undo reverses a whole request. **Later, noted in the spec:** accepting previews before changes are made, and undoing only certain steps of a request.
- Designs can be open **without a tab**. **By default, two background jobs** run at once and the rest wait in a queue shared by all agents. The limit is a setting, with a warning that raising it can slow the Mac.
- **`advance`** runs a simulation for N simulated seconds, or **5 seconds** if no number is given.
- Agents review the *relevant* requirements before building.
- A timeline shows the agent's decisions. Breaking one the user holds means stop and ask.
- Own tools stay in the project unless shared, preferably in Rust, or in Python translated to Rust.
- Codex is used for a few short prompts only.

## What the code check showed
| Finding | Consequence |
|---|---|
| `EngineSession` isn't tied to a tab, and already puts changes to one design in order | Reuse it for headless work and for sharing with agents |
| Outside agents get zee's servers when a session starts (`acp/v1.rs`, `v2.rs`) | Zee can add its own server there, with a token that ties calls to a conversation |
| `McpServer` in `context_server/src/listener.rs` exists but nothing uses it. It lacks a handshake, caller identity and cancelling | Extend it instead of writing another |
| Zed's permission prompts only cover its own agent | **Zee's server must ask by itself**, or Codex could save without the user's OK |
| The engines' catalogues include commands that delete files, install plugins, export or go online | Every command needs a permission class, and unknown ones ask |
| SolidCraft (`batch`) and Kelvin (`apply_batch`) can group commands into one undo step. Our simulators can't | Zee has to track undo per request itself |
| Mechanisms and circuits are drawn with mouse input sent through `frame` | They need real commands, such as "add a link from A to B" |

## Design
```
Codex / Claude / Zed Agent ── MCP ──> zee's MCP server ──> EngineSession ──> SolidCraft, Kelvin, simulators
                                          │
              tool descriptions, skills, permissions, jobs, activity log
```

**New crate `crates/engineering_agent`:** the MCP server, permissions, jobs and activity log. It must not name any particular tool.

**A tool is a folder** with `tool.toml` (name, file types, when to use it, how to start it, permission classes of its commands) and `SKILL.md`. Built-in ones go in `assets/engineering_tools/<name>/`; a project's own go in `zee-tools/<name>/`. The index that agents see is generated from these.

**Server tools**
| Tool | Does | Asks first |
|---|---|---|
| `overview` | Open designs, workbenches, jobs | No |
| `read_skill` | A workbench's skill | No |
| `open_design` | Opens a design without a tab; returns its state and linked requirements | No |
| `find_commands` | Searches the live catalogue, with full argument help | No |
| `run_commands` | Runs one or more commands on a design | By class |
| `check` | The engine's checks and measurements | No |
| `picture` | An image of the design | No |
| `undo` | Reverses the agent's last request | If later work would go too, or by the file's label |
| `save`, `export` | Write files | **Yes**, until always allowed |
| `start_job`, `job` | Start, read or stop background work, including `advance` | By class |
| `notes` | Reads and writes project notes | For requirements |

**Permission classes:** read, edit, write files, reach outside (network, programs, plugins). A command without a class asks. A test lists unclassified commands, so an engine upgrade can't add a silent one.

**Asking:** the question appears in the agent's conversation through `AcpThread::request_tool_call_authorization`. For clients outside the panel, zee shows it in its window.

**Undo:** `EngineSession` records who made each undo step. `undo` steps back over the agent's request freely if nothing newer sits on top. Otherwise it asks first and names the changes that would go too. A file can be labelled **Ask Before Undoing** or **Never Undo**; only a person can change a label. In the panel, a request is one user message. For outside clients, it is one `run_commands` call.

**Project notes:** one Markdown file beside the `.zee` file, with goals, requirements (`R-1`), decisions (`D-1`) and things not to change.

## Milestones

### 1. Review and update the spec
In `spec/docs/requirements.xml`:
- **Rewrite:** AG-01 to AG-03 and AG-05 to AG-09 to match the design above; ENG-02 and ENG-07 where they mention agents.
- **Answer:** Q-06 (what needs approval), Q-08 (Codex first, then Claude) and Q-17 (what an own tool is made of). Q-20 gets the default of two jobs, the queue and the setting; two *visible* simulations slowing each other stays open.
- **Add:** skills, tool descriptions, simulator kit, jobs and `advance`, project notes, decision timeline and Hold.
- **Add as later features (`todo`):** accepting or rejecting previews before a change is made, and undoing certain steps of an agent's request instead of all of it.
- **Correct:** agent steps in FLOW-01, 03 and 06, and any progress marks that no longer match the code.

*Done when:* the file validates and every entry has a progress mark. **The user reads this before any code is written.**

### 2. Prove the risky parts
Small experiments, kept as tests where useful:
1. Codex in zee sees a server with one harmless tool (one short prompt).
2. Zee can show its own permission question in a Codex conversation.
3. One undo reverses a request of several commands in SolidCraft, Kelvin and one simulator. If the user has edited since, zee notices before anything is undone, so that it can ask.

*Done when:* all three work. If one fails, I come back with options before building on it.

### 3. The server, with Mechanical and Electrical CAD
- Extend `listener.rs`: handshake with instructions, caller identity, cancelling.
- Add a hidden start option, as `--askpass` does, that connects an agent's standard input and output to zee's socket. Outside clients use the same option, and the socket is readable by this user only.
- Register the server through `ContextServerDescriptorRegistry`; add the per-conversation token in `acp/v1.rs` and `v2.rs`.
- Headless opening: move the engine selection and trust check out of `Design::connect` (`engineering_workbench/src/design.rs`) so tabs and the server share them. Restricted projects stay blocked.
- **Unsaved headless work counts when zee quits**, just like an open tab.
- Jobs with the shared queue, a list to open or stop them, and the limit on the **Engineering** settings page (default 2, with its warning).
- Permission answers for saves and exports (once, always for this file type, always), listed in the settings, and the undo labels in a file's right-click menu.
- Skills for both workbenches, based on the engines' own guidance, and the activity log.
- **Dummy tool test:** a tiny tool is added from its folder alone.

*Done when:* the scripted client opens a plate without a tab, measures it, changes its thickness, is stopped at saving until approved, and undoes the request. A third job waits in the queue. The dummy tool works with no server change. Codex answers "How thick is this plate?" and changes it while the user watches.

### 4. Add to Agent
- A right-click entry and a shortcut in every workbench add the selection to the agent's text box.
- Add a design item to `AgentContextSelection` (`agent_ui/src/completion_provider.rs`) and `MentionUri` (`acp_thread/src/mention.rs`). It carries the file, exact item, measurements with units and design version.
- Clicking it in the conversation selects the item again. If it no longer exists, zee says so.

*Done when:* a face, a resistor and a mechanism link can each be added, sent and found again.

### 5. Simulator kit
- New `tooling/simulator_kit`: a Rust library with the shared request loop, MCP, undo, recovery copies and `advance`. It replaces the near-identical loops in `studies`, `mechanism` and `circuitjs`.
- `advance` takes a number of simulated seconds (default 5), works in short steps, reports progress, can be stopped and has a time limit. Results don't depend on how busy the Mac is.
- Give mechanisms and circuits direct commands to add, connect, change and remove parts, using the same code as the mouse.
- Skills for circuits, mechanisms, control, wings, propellers and heat.
- Move one simulator at a time, `studies` first, keeping its tests passing.

*Done when:* the scripted client builds a four-bar linkage and an RC filter from nothing, advances both by 5 seconds in parallel, and matches the known answers. All existing simulator tests pass.

### 6. Notes, decisions and Hold
- `notes`, plus a skill step to read the relevant requirements first. Changing a requirement asks.
- A **Timeline** tab: zee's log of changes and checks, together with decisions the agent records (what, why, alternatives, evidence). It doesn't show raw thinking.
- **Hold** on a decision: every later agent is told about it. Measurable ones are checked after each change; breaking one stops the agent's work and asks.
- Zee keeps its own copy of holds, so editing the notes file can't remove one unnoticed.

*Done when:* holding "wall at least 3 mm" stops a scripted agent that makes it 2 mm, also in a new conversation. **This is the first complete version.**

### 7. "Build me a simulator that…"
Separate go-ahead, with its own short plan: the agent writes the tool, its skill and tests; zee adds the workbench while running (`WorkbenchKind` is a fixed list today); approval before the first run; no file or network access by default; help installing Rust; a Python version serves as a check on the Rust one.

## Risks
- **An agent can get around the server.** Codex can edit files or run programs with its own tools, under its own permissions. Zee's rules cover only what goes through zee. Zee already notices files changed outside it, and the skills say to use the server.
- **Two questions for one action**, from the agent and from zee. Marking tools as read-only reduces this.
- **Copies for trying variants** can break links between files in an assembly. Milestone 3 tests this; if it fails, variants start with single parts only.
- **Codex may treat servers differently from what the protocol says.** Milestone 2 finds out first.
- **Changes to Zed's own files** (`acp`, `agent_ui`) make later Zed updates harder, so they stay small.

## Verification
- **Scripted client:** an MCP client in Rust tests drives the real server with the real engines, on temporary copies. No prompts used.
- **Codex:** at most three short prompts per milestone. The "bracket for an existing board" job comes once, after milestone 6.
- **Each milestone:** tests of the changed crates, the full wider and engineering suites, `./script/clippy`, `cargo fmt --check`, and a run in the real app. The spec's progress marks change in the same commit.
- **Housekeeping:** close test windows and trim build files before the next milestone. One or more commits per milestone; **pushing asks each time**.
- **Stops for the user:** after milestones 1 and 2, then a short list of things to try after each one.
