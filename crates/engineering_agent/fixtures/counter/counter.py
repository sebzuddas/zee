#!/usr/bin/env python3
"""The smallest tool that works in Zee: MCP over standard input and output."""

import json
import sys

path = None
values = [0]
position = 0
saved = 0
revision = 0


def open_file(arguments):
    global path, values, position, saved, revision
    path = arguments["path"]
    with open(path, encoding="utf-8") as file:
        values = [int(file.read().strip() or 0)]
    position, saved, revision = 0, values[0], revision + 1
    return {}


def state(_):
    return {
        "revision": revision,
        "undo": position,
        "redo": len(values) - 1 - position,
        "is_modified": values[position] != saved,
    }


def save(_):
    global saved
    with open(path, "w", encoding="utf-8") as file:
        file.write(f"{values[position]}\n")
    saved = values[position]
    return {}


def move(steps):
    def run(_):
        global position, revision
        if not 0 <= position + steps < len(values):
            raise ValueError("there is nothing to undo or redo")
        position, revision = position + steps, revision + 1
        return {}

    return run


def add(arguments):
    global position, revision
    del values[position + 1 :]
    values.append(values[position] + int(arguments["by"]))
    position, revision = position + 1, revision + 1
    return {"count": values[position]}


def get(_):
    return {"count": values[position]}


NUMBER = {"type": "integer", "description": "How much to add"}
TEXT = {"type": "string"}
TOOLS = {
    # Zee needs these five.
    "open": (open_file, "Opens a file.", {"path": TEXT}, False),
    "state": (state, "Tells whether there are changes.", {}, True),
    "save": (save, "Saves the file.", {}, False),
    "undo": (move(-1), "Undoes a step.", {}, False),
    "redo": (move(1), "Redoes a step.", {}, False),
    # These are the commands of the tool.
    "get": (get, "Reads the count.", {}, True),
    "add": (add, "Adds to the count.", {"by": NUMBER}, False),
}


def answer(method, parameters):
    if method == "initialize":
        return {
            "protocolVersion": parameters["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "counter", "version": "1"},
        }
    if method == "tools/list":
        return {
            "tools": [
                {
                    "name": name,
                    "description": description,
                    "inputSchema": {
                        "type": "object",
                        "properties": properties,
                        "required": list(properties),
                    },
                    "annotations": {"readOnlyHint": is_read_only},
                }
                for name, (_, description, properties, is_read_only) in TOOLS.items()
            ]
        }
    if method == "tools/call":
        try:
            run = TOOLS[parameters["name"]][0]
            text, is_error = json.dumps(run(parameters.get("arguments", {}))), False
        except (KeyError, ValueError, OSError) as error:
            text, is_error = str(error), True
        return {"content": [{"type": "text", "text": text}], "isError": is_error}
    return {}


for line in sys.stdin:
    request = json.loads(line)
    if "id" in request:
        result = answer(request["method"], request.get("params", {}))
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
