#!/usr/bin/env python3
"""Save the prompts of a Claude Code session as files.

    extract_prompts.py TRANSCRIPT.jsonl OUT_DIR   write to OUT_DIR/<session id>/
    extract_prompts.py --hook                      as a Claude Code hook: reads the hook's
                                                   JSON on stdin and writes to
                                                   <project dir>/agents/claude/<session id>/

Each prompt goes in its own numbered file (01.md, 02.md, …) with its time. README.md
lists them under the session's title, and session.json holds the same as metadata
(session id, title, working directory, and each prompt's time, kind and file). Kept:
what the user typed (pasted text included) and their answers to questions Claude asked
(AskUserQuestion). Left out: slash commands and their output, compaction summaries and
system messages. Running it again rewrites the files, so it can run after every turn.

The same file is used in two places: the user-level hook on the VPS
(~/.claude/settings.json) and a copy committed in each repo at .claude/hooks/, run by
that repo's .claude/settings.json on any machine. When both are set up, the user-level
one steps aside for the repo's copy, so the work is done once.
"""
import json
import os
import re
import sys

REPO_COPY = os.path.join('.claude', 'hooks', 'extract_prompts.py')


def read(transcript):
    items, title, ai_title = [], None, None
    for line in open(transcript, encoding='utf-8'):
        try:
            d = json.loads(line)
        except ValueError:
            continue
        if d.get('type') == 'custom-title' and d.get('customTitle'):
            title = d['customTitle']
        if d.get('type') == 'ai-title' and d.get('aiTitle'):
            ai_title = d['aiTitle']
        if d.get('type') != 'user' or d.get('isMeta') or d.get('isCompactSummary'):
            continue
        c = d.get('message', {}).get('content', '')
        if isinstance(c, list):
            # Answers to questions asked with AskUserQuestion come back as tool results.
            for b in c:
                if isinstance(b, dict) and b.get('type') == 'tool_result':
                    t = b.get('content')
                    if not isinstance(t, str):
                        t = ' '.join(x.get('text', '') for x in t or [] if isinstance(x, dict))
                    if t.startswith('The user answered'):
                        items.append((d.get('timestamp', ''), 'answer', t.split('. Read the answers carefully')[0]))
            c = '\n'.join(b.get('text', '') for b in c if isinstance(b, dict) and b.get('type') == 'text')
        if not c.strip() or re.match(r'\s*<(command-name|command-message|local-command|system-reminder|cross-session-message)', c):
            continue
        if c.lstrip().startswith('[Cross-session idle notice]'):
            continue
        c = re.sub(r'</?pasted_content[^>]*>', '', c).strip()
        items.append((d.get('timestamp', ''), 'prompt', c))
    items.sort(key=lambda x: x[0])
    return items, title or ai_title


def prompts(transcript):
    return read(transcript)[0]


def write(transcript, out, cwd=None):
    sid = os.path.basename(transcript).removesuffix('.jsonl')
    items, title = read(transcript)
    if not items:
        return None
    dest = os.path.join(out, sid)
    os.makedirs(dest, exist_ok=True)
    index = [f'# {title}\n' if title else f'# Claude Code session {sid}\n',
             f'Prompts from Claude Code session `{sid}`.\n']
    meta = {'tool': 'claude-code', 'session_id': sid, 'title': title, 'cwd': cwd,
            'first': items[0][0], 'last': items[-1][0], 'prompts': []}
    for i, (ts, kind, text) in enumerate(items, 1):
        name = f'{i:02d}.md'
        with open(os.path.join(dest, name), 'w', encoding='utf-8') as f:
            f.write(f'<!-- {ts} · {kind} -->\n\n{text}\n')
        first = text.splitlines()[0][:90] if text else ''
        note = ' (answer to a question)' if kind == 'answer' else ''
        index.append(f'{i}. [{ts[:16].replace("T", " ")}]({name}){note}: {first}')
        meta['prompts'].append({'n': i, 'timestamp': ts, 'kind': kind, 'file': name})
    with open(os.path.join(dest, 'README.md'), 'w', encoding='utf-8') as f:
        f.write('\n'.join(index) + '\n')
    with open(os.path.join(dest, 'session.json'), 'w', encoding='utf-8') as f:
        json.dump(meta, f, ensure_ascii=False, indent=2)
        f.write('\n')
    return dest, len(items)


if __name__ == '__main__':
    if sys.argv[1:] == ['--hook']:
        hook = json.load(sys.stdin)
        transcript = hook.get('transcript_path')
        # The folder the session was started in, even after a `cd` elsewhere.
        root = os.environ.get('CLAUDE_PROJECT_DIR') or hook.get('cwd') or os.getcwd()
        repo_copy = os.path.realpath(os.path.join(root, REPO_COPY))
        if os.path.isfile(repo_copy) and repo_copy != os.path.realpath(__file__):
            sys.exit(0)  # the repo's own hook does it
        if transcript and os.path.isfile(transcript):
            write(transcript, os.path.join(root, 'agents', 'claude'), root)
    elif len(sys.argv) == 3:
        print(write(sys.argv[1], sys.argv[2]))
    else:
        sys.exit(__doc__)
