#!/usr/bin/env node
// Finds pipelines in the shell scripts whose reader may stop before the
// writer is done: `… | grep -q` (or `-m`), run by the script's own shell.
//
// Under `set -o pipefail` such a pipeline fails at random: grep leaves at
// the first match, and a writer still writing (ssh, curl, journalctl, any
// output that arrives in several pieces) gets SIGPIPE, so the pipeline
// reports a failure although the line was there. A negated check (`… &&
// fail`, `! …`) then passes although the line was there. Read the output
// first instead: `grep -q PATTERN <<<"$(vm '…')"`. A pipe inside the
// command a test VM runs (`vm 'a | grep -q b'`) is not affected: the VM's
// shell has no pipefail.
//
// Looked at: the script's own code, `$( )` in it, and the checks given to
// `wait_for` and `eval` as strings, which the script's shell runs. Quoted
// strings for other commands are text. A line may end in
// `# pipe checked: <reason>` to be left out.
//
// Usage: node scripts/check-test-pipes.mjs scripts/*.sh

import { readFileSync } from 'node:fs'

const EARLY = /^\|\s*grep\s+(?:-[A-Za-z]+\s+)*(?:-[A-Za-z]*[qm]|--quiet|--silent|--max-count)/

// The commands whose string arguments are code this shell runs: `wait_for
// WHAT CHECK [SECONDS]`, `eval CODE`, after `if`, `!` or `(`, and across
// continued lines.
const EVALUATES = /^(?:(?:if|while|until|!|\()\s*)*(?:wait_for\s+(?:"[^"]*"|'[^']*'|\S+)\s+|(?:\S+\s+)?eval\s+)$/

/** Whether a quoted string beginning after `command` is code to scan. */
function evaluated(command) {
  return EVALUATES.test(command.replace(/\\\n/g, ' ').trimStart())
}

/** Scans `text` as shell code; reports offsets of early-exit pipes. */
function scan(text, base, report) {
  // Stack of contexts: N code, S single quotes, D double quotes, C $( ).
  const stack = [{ kind: 'N', depth: 0 }]
  let i = 0
  let commandStart = 0
  const heredocs = []
  while (i < text.length) {
    const c = text[i]
    const top = stack[stack.length - 1]
    if (c === '\n') {
      if (heredocs.length > 0 && top.kind !== 'S' && top.kind !== 'D') {
        // Skip the bodies of the heredocs begun on this line.
        for (const end of heredocs.splice(0)) {
          for (;;) {
            const next = text.indexOf('\n', i + 1)
            const line = text.slice(i + 1, next === -1 ? text.length : next)
            i = next === -1 ? text.length : next
            if (line.trim() === end || next === -1) break
          }
        }
      }
      if (top.kind === 'N' || top.kind === 'C') commandStart = i + 1
      i += 1
      continue
    }
    if (top.kind === 'S') {
      if (c === "'") {
        stack.pop()
        if (top.evaluated) scan(text.slice(top.start, i), base + top.start, () => report(base + top.start, base + top.start))
      }
      i += 1
      continue
    }
    if (top.kind === 'D') {
      if (c === '\\') {
        i += 2
        continue
      }
      if (c === '"') {
        stack.pop()
        if (top.evaluated) {
          // The string is code its command runs: scan its text as such.
          const body = text.slice(top.start, i).replace(/\\([\\"$`])/g, '$1')
          scan(body, base + top.start, () => report(base + top.start, base + top.start))
        }
        i += 1
        continue
      }
      if (text.startsWith('$(', i) && !text.startsWith('$((', i)) {
        stack.push({ kind: 'C', depth: 0 })
        i += 2
        continue
      }
      i += 1
      continue
    }
    // Code: N or C.
    if (c === '\\') {
      i += 2
      continue
    }
    if (c === '#' && (i === 0 || /[\s;&|()]/.test(text[i - 1]))) {
      const next = text.indexOf('\n', i)
      i = next === -1 ? text.length : next
      continue
    }
    if (c === "'" || c === '"') {
      const command = text.slice(commandStart, i)
      stack.push({ kind: c === "'" ? 'S' : 'D', start: i + 1, evaluated: evaluated(command) })
      i += 1
      continue
    }
    if (text.startsWith('<<<', i)) {
      // A here-string, not a heredoc.
      i += 3
      continue
    }
    const heredoc = /^<<-?\s*(['"]?)([A-Za-z_][A-Za-z_0-9]*)\1/.exec(text.slice(i, i + 64))
    if (heredoc) {
      heredocs.push(heredoc[2])
      i += heredoc[0].length
      continue
    }
    if (text.startsWith('$(', i) && !text.startsWith('$((', i)) {
      stack.push({ kind: 'C', depth: 0 })
      i += 2
      commandStart = i
      continue
    }
    if (top.kind === 'C') {
      if (c === '(') top.depth += 1
      else if (c === ')') {
        if (top.depth === 0) {
          stack.pop()
          i += 1
          continue
        }
        top.depth -= 1
      }
    }
    if (c === ';' || c === '&' || (c === '|' && text[i + 1] === '|')) {
      commandStart = i + (text[i + 1] === c ? 2 : 1)
    } else if (c === '|' && text[i - 1] !== '|' && EARLY.test(text.slice(i))) {
      report(base + i)
    }
    i += 1
  }
}

let found = 0
for (const path of process.argv.slice(2)) {
  const text = readFileSync(path, 'utf8')
  const lines = text.split('\n')
  const lineOf = (offset) => text.slice(0, offset).split('\n').length
  scan(text, 0, (at, string) => {
    // Offsets inside an evaluated string are relative to its unescaped
    // text: name the line the string begins on.
    const line = lineOf(string ?? at)
    if (/# pipe checked:/.test(lines[line - 1])) return
    found += 1
    console.error(`${path}:${line}: a pipe into grep -q/-m under pipefail: ${lines[line - 1].trim()}`)
  })
}
if (found > 0) {
  console.error(`\n${found} pipe(s): read the output first, e.g. grep -q PATTERN <<<"$(vm '…')"`)
  process.exit(1)
}
