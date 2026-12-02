// fan-out: run units in dependency order across a fixed pool of named slots.
export const meta = {
  name: 'fan-out',
  description: 'Runs dependent units across a pool of named slots',
}

const SLOTS = ['slot-a', 'slot-b']

const UNITS = [
  { id: 'a', after: [] },
  { id: 'b', after: [] },
  { id: 'c', after: [] },
  { id: 'd', after: ['a', 'c'] },
]

export default async function () {
  const withSlot = pool(SLOTS)
  return await dag(UNITS, (unit, deps) =>
    withSlot(async slot => {
      const done = await agent({
        profile: 'opus',
        name: `${unit.id}-${slot}`,
        worktree: slot,
        stay: false,
        prompt: `Build ${unit.id} on ${slot} after [${deps.map(dep => dep.id).join(', ')}]`,
      })
      return { id: unit.id, slot, deps: deps.map(dep => dep.id), report: done.report }
    }),
  )
}
