// babysit-pr: watch the worktree's pull request until it merges, sending a sweeper whenever
// it needs one, then rule on the notes the team left.
//
// The checks/ and prompts/ files sit beside this file. checks/notes.py classifies the open
// entries of the team's notes without paying a judge for the shapes it knows.
export const meta = {
  name: 'babysit-pr',
  description: 'Sweeps a pull request until it merges, then triages the notes the team left',
}

// A brief: a prompt file, and the values it needs as JSON under it.
const brief = (path, data) =>
  file(path + '.md') + '\n\n' + JSON.stringify(data, null, 2)

// What keeps the pull request open, or its end. A pending CI waits.
const PR = [
  { outcome: 'merged', when: 'pr=merged' },
  { outcome: 'closed', when: 'pr=closed' },
  { when: 'ci=pending' },
  { outcome: 'sweep', when: 'pr=open' },
]

// Five sweeps, each read against the forge again. A sweeper that died or timed out is read
// the same way: the forge says what it left.
async function merged() {
  for (let sweep = 1; sweep <= 6; sweep++) {
    const pr = await cases(PR, { timeout: '2d' })
    if (pr.outcome === 'merged') return
    if (pr.outcome === 'closed') throw new Error('the pull request was closed')
    if (sweep === 6) break
    await agent({ profile: 'sweeper', stay: false, timeout: '6h',
                  prompt: brief('prompts/sweep', { watch: pr }) })
      .catch(failure => failure)
  }
  throw new Error('the pull request is still open after five sweeps')
}

// none, needed (every entry has a shape the triage agent handles), or unsure.
const notes = async () => JSON.parse((await shell({
  command: 'uv run --script "$RIMZ_WORKFLOW_FILES"/checks/notes.py', timeout: '5m' })).stdout)

export default async function () {
  await merged()
  // Three triage rounds, each read again after. A judge decides whether notes of an unknown shape
  // need one.
  for (let round = 1; round <= 4; round++) {
    const open = await notes()
    if (open.outcome === 'none') return { pr: 'merged', notes: 'ruled' }
    if (round === 4) break
    if (open.outcome === 'unsure') {
      const ruling = await agent({
        profile: 'haiku', stay: false, timeout: '3d', prompt: brief('checks/triage-judge', { open }),
        schema: { type: 'object', required: ['outcome'],
                  properties: { outcome: { enum: ['skip', 'triage'] }, answer: { type: 'string' } } } })
      if (ruling.outcome === 'skip') return { pr: 'merged', notes: 'skipped' }
      open.answer = ruling.answer
    }
    await agent({ profile: 'yagni', stay: false, timeout: '1d', prompt: brief('prompts/triage', { open }) })
  }
  throw new Error('the notes are still open after three triage rounds')
}
