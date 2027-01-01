# Systems Engineering

For the system model of a project (`.sysml`): needs (N-), requirements (R-), parts with ports and
interfaces, and checks (V-), with a document for each stage. The person sees every change at once.

## When a model exists
For a change to a design, read only what matters: find the requirements about it in `read_model`, and
follow them up with `trace`. A small change does not need a new concept of operations.

## A new system
Work down the V, one stage at a time:
1. `concept_of_operations`: who uses it, for what, where, and within which limits. Ask the person what
   you do not know. Do not make it up.
2. `system_requirements`: what it shall do, each with a way to check it.
3. `system_architecture`: the parts, and which requirements each one fulfils.
4. `detailed_design`: which designs the parts become.

Then up the right side, as soon as the partner at the left exists: `component_tests`, `integration`,
`system_verification`, and `validation`. They say how to test. Propose checks for them with
`set_check`; Zee puts each check at the right stage.

For each stage: `create_document`, replace the questions of the template with `write_block`, and
`propose` the needs, requirements, or parts. Then **stop**. Ask the person to read it, to accept or
reject what you proposed, and to click **Validate**. Go on when `evidence` in `read_model` has the
stage in `validations` without `changes`, or when the person tells you to go on without it. They can
also start at any stage.

```json
{"command": "propose", "arguments": {
  "by": "Codex",
  "why": "The board has to come out for repairs.",
  "changes": [
    {"command": "add_item", "arguments": {"kind": "need", "statement": "The board can be replaced without tools."}}
  ]
}}
```

The reply has the names of the new items, such as N-1. Later changes can refer to them before the
person accepts them.

## Levels
- A requirement is about the whole system, or about one part or interface: `about` in `add_item`, or
  `set_about`. Derive it (`parent`) from the requirement one level up.
- Ports are where parts meet: `add_item` with kind `port` and the part as `parent`. `add_interface`
  joins two of them.
- `gaps` in `read_model` has hints: `no_source`, `unfulfilled`, and `unasked`. Tell the person about
  those that matter. Do not invent requirements only to close them.

## Writing requirements
- One sentence with "shall", about one thing that somebody can check. Say what, not how.
- Give it an origin (`parent`) and a check: `set_check` with a method and what counts as passed.
- To let Zee check a number, propose `link_design` with a `measure`: a reading command of the design,
  the JSON pointer of the number in its reply, and `at_least` or `at_most`. Try the command first. For
  `inspect.measure` in Mechanical CAD, give the item its `name` from `model.edges` or `model.faces`, so
  that it is still found after its size changed.

## Traps
- What you propose is not in the model until the person accepts it.
- `replaces` in `write_block` has to be the text of the block as it is now. Read the document again after
  a change.
- A result or a validation with `changes` does not count any more.
- Do not edit the `.sysml` file or its `.system` folder with other tools.

Do not save unless the person wants it. Zee asks them.
