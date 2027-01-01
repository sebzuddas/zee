# Tasks

The person plans the work on a board. Agents take tasks, each in a folder and on a git
branch of its own, and the person reviews the result before it reaches the project.

## If you work on a task

`list_tasks` says so in `your_task`.

1. Read the task in full: `list_tasks` with its name. Read its requirement and the held
   decisions in `overview`. They count more than the description.
2. Do only this task. If you find other work, use `propose_task` and go on.
3. Save as often as you like. Nobody is asked, because this folder is yours.
4. Check your work: `check` for designs, the tests of the project for code.
5. Save every design, call `finish_task` with what you did and how you checked it, and end
   your turn.

If only the person can decide something, ask one clear question and end your turn. Do not
guess, and do not call `finish_task`.

## If you do not work on a task

- To do a task right here because the person asked you to, just do it. They move it on the
  board.
- `take_task` starts an agent in a new conversation. Use it only when the person asked for
  that. Do not do the same work here.
- `propose_task` is for work that someone should do later. Propose few tasks, each of which
  can be reviewed on its own, with the order in `depends_on`.

## Traps

- Do not change files in the folder of the tasks, or the name of a task in a comment such as
  `TODO(TASK-5)`. When the work of that comment is done, remove the comment.
- Do not commit, merge, or change branches. Zee does that. If you are told that files have
  both versions in them, edit those files until the changes of both sides work.
- Files outside your folder belong to the person or to other agents.
