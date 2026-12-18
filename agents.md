Please maintain a history of all prompts (user messages) in this repo under
agents/<claude,gemini,etc.>/<session>/<msg>.

For Claude Code this is automatic, on any machine: the repo's own Stop hook
(.claude/settings.json → .claude/hooks/extract_prompts.py) writes
agents/claude/<session>/NN.md, a README.md index under the session's title and a
session.json with the metadata (times, kinds, files) after every turn. Because that runs
after the turn, run it yourself before committing, so the latest prompt goes in the same
commit:

    python3 .claude/hooks/extract_prompts.py \
        ~/.claude/projects/<project>/<session>.jsonl agents/claude

Other agents (no hook): save each prompt by hand in the same layout, under
agents/<agent name>/.

This repo is public, so agents/ is in .gitignore: the history is kept on the
machine only, never committed.
