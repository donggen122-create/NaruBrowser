---
name: "skill-creator"
description: "Use when the user asks to make, write or save a new skill, or to turn a procedure they described into a reusable skill."
---

# Making a skill

A skill is a folder with one `SKILL.md` that tells you how to do one kind of task. Make it in the user skill folder, which is `skills/user` inside the data folder of the application named in your prompt.

## Steps

1. Settle the purpose in one sentence. One skill does one thing; if the user describes two, make two skills.
2. Choose the name: a few short lower-case words joined by hyphens, such as `weekly-report` or `invoice-check`.
3. Write the description. It is what you will see in the list of skills in later sessions, so put the trigger in it: say when the skill applies ("Use when the user asks for ..."), not how it works.
4. Write the body as a short procedure: numbered steps, each one an action. Leave out background the model already knows. If something is long and needed only sometimes, put it in a file under `references/` and say in the body when to read it.
5. Create the file with `write_file` at `<data folder>/skills/user/<name>/SKILL.md`. Do not overwrite a skill that is already there without asking the user.
6. Tell the user the name and where the skill is, and what makes it apply.

## File format

The file starts with a frontmatter block that has only `name` and `description`, both as strings in double quotes. The body follows after the closing line.

```
---
name: "weekly-report"
description: "Use when the user asks for the weekly report of a project."
---

# Weekly report

1. Ask which project, if the user did not say.
2. ...
```

## Rules

- No other frontmatter keys.
- Do not put secrets, passwords or personal data in a skill.
- Keep the body brief; a skill that needs pages of text is usually several skills.
