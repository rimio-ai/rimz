// land: carry a finished team's PR to merge, then rule on what the team left.
//
// It restates the factory's land graph (~/.agents/factory/workflows/land/) as a script, with
// the same steps and the same scripts. Each script under checks/ reads what it is told from
// input, where the graph hands it the answer that routed to it, and each is safe to run twice:
// a send of a PR that is already sent, or merged, answers sent.
//
// Different from the factory's graph:
// - No step is promised to run once. A step the machine died under is started again, and
//   after a failure the whole of land() may run again from its top. Every step of it asks
//   where the world stands (the team, the forge, the notes), so what is done is not redone.
// - The six repairs are this file's own loop count, where today they are a cap on the fix
//   step.
// - After a failure an agent stays open beside the user. It fixes the cause and answers
//   again, and land() goes around once more, where today's debugger resumes the run at a
//   step it names. Three rounds, then the run ends failed.
// - The triage agent ends its own session when the notes hold nothing open: its prompt runs
//   "checks/notes.py after" at the end of each ruling. Today a rest check does that for it.
// - A run that hits its timeout or its launch cap ends failed and opens no agent.
export const meta = {
  name: 'land',
  description: "Carries a finished team's PR to merge, then rules on what the team left",
}

// Run a check where a failed check becomes a failed outcome so the run goes on.
const attempt = (path, words, options) =>
  check(path, words, options).catch(
    onCause(['exit', 'died', 'timeout', 'invalid'], failure => ({
      outcome: 'failed',
      failure: describe(failure),
    })),
  )

// What an agent is told of a failure: a block's failure carries its own fields (a command's
// log path stands for its output), and any other error its message.
const told = failure => ({
  ...failure, stdout: undefined, reason: failure.reason ?? failure.message })

// One turn of an agent in the checkout. Dead or timed out, the run goes on: the resend after
// it sends whatever the agent pushed. A question stays open in the pane for the user.
const turn = (profile, name, timeout, data) =>
  agent({ profile, stay: false, timeout, prompt: brief('prompts/' + name + '.md', data) })
    .catch(failure => failure)

// What keeps the PR out, or its end, in the order the forge decides it: merged or closed, or,
// while it is open, a dequeue, then (while it is not queued) a conflict, a red CI, or a green PR
// that is neither queued nor armed. A conflict reads before any ci reading, since GitHub starts
// no PR CI on a conflicted head. A queued PR waits even when its CI is red, and a green PR has
// thirty minutes to reach the queue before it counts.
const FORGE = [
  { outcome: 'merged', when: 'pr=merged' },
  { outcome: 'closed', when: 'pr=closed' },
  { outcome: 'dequeued', when: 'pr=open && pr.queue=dequeued' },
  { when: 'pr=open && pr.queue=queued' },
  { outcome: 'conflicted', when: 'pr=open && pr.mergeable=conflicting' },
  { outcome: 'red', when: 'pr=open && ci=failed' },
  { outcome: 'unqueued', when: 'pr=open && ci=passed && pr.queue=none', for: '30m' },
]

async function land() {
  // Close the team. Whatever it answers, the send sees a team still busy and asks for a sweep.
  await attempt('checks/team.py', ['close'], { outcomes: ['closed', 'busy'], timeout: '5m' })

  const sent = await attempt('checks/send.py', [], { outcomes: ['sent', 'sweep'], timeout: '20m' })
  if (sent.outcome !== 'sent') {
    // The sweeper's leftovers, the AGENTS.md cleanup when the branch touched one, then the
    // send. A check that cannot tell costs a cleanup.
    await turn('sweeper', 'sweep', '3h')
    const touched = await attempt('checks/agentsmd.py', [], {
      outcomes: ['none', 'touched'],
      timeout: '5m',
    })
    if (touched.outcome !== 'none') await turn('prompter', 'agentsmd', '2h')
    await attempt('checks/send.py', ['resend'], { outcomes: ['sent', 'sweep'], timeout: '10m' })
  }

  // Six repairs: a rebase, a CI fix, or a PR made ready, then the send. Whatever the resend
  // says, the forge's cases come next: they name what keeps the PR out. Three days without an
  // outcome is a timeout, which ends this round.
  for (let n = 1; ; n++) {
    const pr = { outcome: (await cases(FORGE, { timeout: '3d' })).outcome }
    if (pr.outcome === 'merged') break
    if (pr.outcome === 'closed') return { pr: 'closed' }
    if (n > 6) throw new Error('the PR is still out after six repairs')
    await turn('fixer', 'fix', '3h', { watch: pr })
    await attempt('checks/send.py', ['resend'], { outcomes: ['sent', 'sweep'], timeout: '10m' })
  }

  await shell({ command: 'cargo clean', timeout: '10m' }).catch(failure => failure)

  // Triage runs only when the team notes hold something to rule on. One small read of the
  // text outside any notes entry settles an unsure sift, and a read that fails costs a triage
  // rather than a lost note. A sift that exits without answering ends this round.
  let notes = await check('checks/notes.py', ['sift'], {
    outcomes: ['none', 'needed', 'unsure'],
    timeout: '5m',
  })
  if (notes.outcome === 'unsure') {
    notes = await agent({
      profile: 'haiku', stay: false, timeout: '10m', prompt: brief('checks/notes-read.md'),
      schema: { type: 'object', required: ['outcome'],
                properties: { outcome: { enum: ['none', 'rule'] } } },
    }).catch(() => ({ outcome: 'rule' }))
  }
  if (notes.outcome === 'none') return { pr: 'merged' }

  // Stays open beside the team notes while something waits on the user, and ends its own
  // session when nothing does. A week closes it. However it closed, one more look records
  // what was settled and what was left in the triage report.
  await agent({ profile: 'triager', timeout: '7d', prompt: brief('prompts/triage.md') })
    .catch(failure => failure)
  await check('checks/notes.py', ['after'], { outcomes: ['done'], timeout: '10m' })
  return { pr: 'merged' }
}

// What the repair agent hands in before it ends its session.
const RULING = { type: 'object', required: ['outcome'],
                 properties: { outcome: { enum: ['again', 'stop'] } } }

export default async function () {
  for (let round = 1; ; round++) {
    try {
      return await land()
    } catch (failure) {
      if (round === 3) throw failure
      // An agent that stays open beside the user and waits for them. It answers again once the
      // cause is fixed. A stop, or a pane closed with no answer, ends the run failed.
      const ruling = await agent({ profile: 'opus', schema: RULING,
                                   prompt: brief('prompts/debug.md', { failure: told(failure) }) })
        .catch(() => undefined)
      if (ruling?.outcome !== 'again') throw failure
    }
  }
}
