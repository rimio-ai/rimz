// Runs once in each fresh context, after the engine's globals and before any module loads. It
// takes away what would let a replay take another path than the pass it replays (the clock, the
// time zone, randomness, the weak collections), and adds `pipeline`, `parallel`, `onCause`,
// `pool`, `dag`, and `describe`. It gives the engine the function that makes a call's failure the
// `Error` the script catches, the makers of each body's `cases`, `poll`, `brief`, and `check`,
// the runner of a module's default export, and the link from a called body's promise to what
// settles its call. Everything it calls once the script has run is taken here first, so a script
// that replaces `Reflect`, `Error`, `Object`, `Promise`, `JSON`, `Map`, `Set`, a block, or a
// prototype's method changes nothing it does.
((catchable, failureCause) => {
  const { apply, construct } = Reflect
  const NativeError = Error
  const fail = sentence => { throw new NativeError(sentence) }
  const refuse = sentence => () => fail(sentence)
  const noClock = refuse(
    "a workflow script has no clock: `await now()` gives the time, which the run's log keeps")
  const noZone = sentence => refuse(`a workflow script has no time zone: ${sentence}`)

  // `Date()` without `new` gives the current time natively, whatever it is passed, so the
  // constructor itself is replaced, and so is the one the prototype points back to.
  // Every other path that reads the host's time zone throws too: the local getters and setters,
  // the text forms but the ISO, UTC, and JSON ones (string coercion included), a date built from
  // its parts, and every string but the ones `zoned` admits. An object is taken only when it
  // really is a date, as its time value.
  const NativeDate = Date
  const proto = NativeDate.prototype
  const { getTime, valueOf } = proto
  const nativeParse = NativeDate.parse
  const byParts = noZone('build a date from its parts with `new Date(Date.UTC(year, month, ...))`')

  // These read a string by index and compare characters, so no method a script can replace runs.
  const digits = (text, at, count) => {
    for (let index = at; index < at + count; index++) {
      if (!(text[index] >= '0' && text[index] <= '9')) return false
    }
    return true
  }
  const number = (text, at, count) => {
    let value = 0
    for (let index = at; index < at + count; index++) value = value * 10 + (text[index] - 0)
    return value
  }
  const field = (text, at, low, high) =>
    digits(text, at, 2) && number(text, at, 2) >= low && number(text, at, 2) <= high
  const clock = (text, at) =>
    field(text, at, 0, 23) && text[at + 2] === ':' && field(text, at + 3, 0, 59)
  const among = (names, text, at) => {
    for (let index = 0; index < names.length; index += 3) {
      if (names[index] === text[at] && names[index + 1] === text[at + 1] &&
        names[index + 2] === text[at + 2]) return true
    }
    return false
  }
  // An ISO date alone, which the language reads as UTC, or an ISO date and time with `Z` or an
  // offset: `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, then `THH:mm`, `:ss`, `.sss`, and the zone.
  const iso = text => {
    let at = 4
    if (text[0] === '+' || text[0] === '-') {
      if (!digits(text, 1, 6) || (text[0] === '-' && number(text, 1, 6) === 0)) return false
      at = 7
    } else if (!digits(text, 0, 4)) {
      return false
    }
    if (at === text.length) return true
    if (text[at] !== '-' || !field(text, at + 1, 1, 12)) return false
    at += 3
    if (at === text.length) return true
    if (text[at] !== '-' || !field(text, at + 1, 1, 31)) return false
    at += 3
    if (at === text.length) return true
    if (text[at] !== 'T' || !clock(text, at + 1)) return false
    at += 6
    if (text[at] === ':') {
      if (!field(text, at + 1, 0, 59)) return false
      at += 3
      if (text[at] === '.') {
        let end = at + 1
        while (end < at + 4 && digits(text, end, 1)) end++
        if (end === at + 1) return false
        at = end
      }
    }
    if (text[at] === 'Z') return at + 1 === text.length
    return (text[at] === '+' || text[at] === '-') && clock(text, at + 1) && at + 6 === text.length
  }
  // The form `toUTCString` writes: `Thu, 01 Jan 2026 09:00:00 GMT`.
  const utc = text => text.length === 29 && among('SunMonTueWedThuFriSat', text, 0) &&
    text[3] === ',' && text[4] === ' ' && field(text, 5, 1, 31) && text[7] === ' ' &&
    among('JanFebMarAprMayJunJulAugSepOctNovDec', text, 8) && text[11] === ' ' &&
    digits(text, 12, 4) && text[16] === ' ' && clock(text, 17) && text[22] === ':' &&
    field(text, 23, 0, 59) && text[25] === ' ' && text[26] === 'G' && text[27] === 'M' &&
    text[28] === 'T'
  const zoned = text => {
    if (iso(text) || utc(text)) return text
    noZone(`give '${text}' its zone, such as \`Z\` or \`+02:00\``)()
  }
  function ScriptDate(...values) {
    if (new.target === undefined || values.length === 0) noClock()
    if (values.length > 1) byParts()
    let value = values[0]
    if (typeof value === 'string') {
      zoned(value)
    } else if (typeof value === 'function' || (typeof value === 'object' && value !== null)) {
      try {
        value = apply(getTime, value, [])
      } catch {
        fail('a date is built from milliseconds, a string with its zone, or another date')
      }
    }
    return construct(NativeDate, [value], new.target)
  }
  ScriptDate.prototype = proto
  ScriptDate.parse = text => {
    if (typeof text !== 'string') fail('a date is parsed from a string with its zone')
    return apply(nativeParse, NativeDate, [zoned(text)])
  }
  ScriptDate.UTC = NativeDate.UTC
  ScriptDate.now = noClock
  const hidden = value => ({ value, writable: true, configurable: true })
  Object.defineProperty(proto, 'constructor', hidden(ScriptDate))
  Object.defineProperty(globalThis, 'Date', hidden(ScriptDate))
  for (const part of ['Date', 'Day', 'FullYear', 'Hours', 'Milliseconds', 'Minutes', 'Month',
    'Seconds']) {
    for (const verb of part === 'Day' ? ['get'] : ['get', 'set']) {
      const name = verb + part
      Object.defineProperty(proto, name,
        hidden(noZone(`use \`${verb}UTC${part}\` in place of \`${name}\``)))
    }
  }
  for (const [name, utc] of [['getYear', 'getUTCFullYear'], ['setYear', 'setUTCFullYear']]) {
    if (name in proto) {
      Object.defineProperty(proto, name, hidden(noZone(`use \`${utc}\` in place of \`${name}\``)))
    }
  }
  Object.defineProperty(proto, 'getTimezoneOffset',
    hidden(noZone('every date is read in UTC, which has no offset')))
  const asText = noZone('write a date as text with `toISOString` or `toUTCString`')
  for (const name of ['toString', 'toDateString', 'toTimeString', 'toLocaleString',
    'toLocaleDateString', 'toLocaleTimeString']) {
    Object.defineProperty(proto, name, hidden(asText))
  }
  Object.defineProperty(proto, Symbol.toPrimitive, {
    value(hint) {
      if (hint !== 'number') asText()
      return apply(valueOf, this, [])
    },
    configurable: true,
  })
  Math.random = refuse('a workflow script has no randomness: take a seed from `args`')

  // QuickJS-NG 0.16.2 lacks the WeakMap cleanup use-after-free fix of 0.18.0.
  delete globalThis.WeakMap
  delete globalThis.WeakSet

  const NativePromise = Promise
  const nativeResolve = NativePromise.resolve
  const nativeReject = NativePromise.reject
  const { then } = NativePromise.prototype
  const NativeArray = Array
  const { isArray } = NativeArray
  const { shift: arrayShift } = NativeArray.prototype
  const NativeMap = Map
  const { get: mapGet, has: mapHas, set: mapSet } = NativeMap.prototype
  const NativeSet = Set
  const { add: setAdd, has: setHas } = NativeSet.prototype
  const { isFinite: isFiniteNumber, isSafeInteger } = Number
  const { assign, defineProperty, keys } = Object
  const { hasOwnProperty } = Object.prototype
  const NativeString = String
  const NativeJson = JSON
  const { parse: jsonParse, stringify: jsonStringify } = NativeJson

  const oxford = items => {
    if (items.length === 1) return '`' + items[0] + '`'
    if (items.length === 2) return '`' + items[0] + '` or `' + items[1] + '`'
    let out = ''
    for (let index = 0; index < items.length - 1; index++) {
      out += '`' + items[index] + '`, '
    }
    return out + 'or `' + items[items.length - 1] + '`'
  }

  const settle = async task => {
    try {
      return { ok: true, value: await task() }
    } catch (error) {
      return { ok: false, error }
    }
  }
  const runAll = promises => {
    const count = promises.length
    if (count === 0) return apply(nativeResolve, NativePromise, [[]])
    return new NativePromise((resolve, reject) => {
      const settled = []
      let left = count
      for (let index = 0; index < count; index++) {
        apply(then, promises[index], [outcome => {
          settled[index] = outcome
          if (--left === 0) {
            const values = []
            for (let pos = 0; pos < count; pos++) {
              if (!settled[pos].ok) {
                reject(settled[pos].error)
                return
              }
              values[pos] = settled[pos].value
            }
            resolve(values)
          }
        }])
      }
    })
  }
  globalThis.pipeline = (items, ...stages) => {
    const own = []
    for (let index = 0; index < items.length; index++) own[index] = items[index]
    const promises = []
    for (let index = 0; index < own.length; index++) {
      const item = own[index]
      promises[index] = settle(async () => {
        let value = item
        for (let stage = 0; stage < stages.length; stage++) {
          value = await stages[stage](value, item, index)
        }
        return value
      })
    }
    return runAll(promises)
  }
  globalThis.parallel = tasks => {
    const own = []
    for (let index = 0; index < tasks.length; index++) own[index] = tasks[index]
    const promises = []
    for (let index = 0; index < own.length; index++) {
      promises[index] = settle(own[index])
    }
    return runAll(promises)
  }

  const catchableSet = new NativeSet(catchable)
  const catchableList = oxford(catchable)
  const failOnCause = sentence => fail('`onCause`: ' + sentence)
  globalThis.onCause = (causes, handler) => {
    const list = typeof causes === 'string' ? [causes] : causes
    if (!isArray(list) || list.length === 0) {
      failOnCause('takes a cause or a list of one or more causes (' + catchableList + ')')
    }
    const wanted = new NativeSet()
    for (let index = 0; index < list.length; index++) {
      const name = list[index]
      if (typeof name !== 'string') {
        failOnCause('cause ' + (index + 1) + ' is not a cause name: expected ' + catchableList)
      }
      if (!apply(setHas, catchableSet, [name])) {
        failOnCause('`' + name + '` is not a catchable cause: expected ' + catchableList)
      }
      apply(setAdd, wanted, [name])
    }
    if (typeof handler !== 'function') {
      failOnCause('takes a handler function')
    }
    return failure => {
      const cause = failureCause(failure)
      if (cause === undefined || !apply(setHas, wanted, [cause])) {
        throw failure
      }
      const checkNotSame = value => {
        if (value === failure) {
          failOnCause(
            'handler returned the failure itself; return a value the run reads instead',
          )
        }
        return value
      }
      const out = handler(failure)
      if (
        out !== null &&
        (typeof out === 'object' || typeof out === 'function') &&
        typeof out.then === 'function'
      ) {
        return apply(then, apply(nativeResolve, NativePromise, [out]), [checkNotSame])
      }
      return checkNotSame(out)
    }
  }

  const failPool = sentence => fail('`pool`: ' + sentence)
  globalThis.pool = slots => {
    let cap
    let names = null
    if (typeof slots === 'number') {
      if (!isSafeInteger(slots) || slots < 1) {
        failPool('takes a positive whole number or a list of one or more distinct slot names')
      }
      cap = slots
    } else if (isArray(slots)) {
      if (slots.length === 0) {
        failPool('takes a positive whole number or a list of one or more distinct slot names')
      }
      const seen = new NativeSet()
      names = []
      for (let index = 0; index < slots.length; index++) {
        const name = slots[index]
        if (typeof name !== 'string' || name.length === 0) {
          failPool('slot ' + (index + 1) + ' must be a non-empty text name')
        }
        if (apply(setHas, seen, [name])) {
          failPool('duplicate slot name `' + name + '`')
        }
        apply(setAdd, seen, [name])
        names[index] = name
      }
      cap = names.length
    } else {
      failPool('takes a positive whole number or a list of one or more distinct slot names')
    }

    const busy = []
    const waiters = []
    const takeFree = () => {
      for (let index = 0; index < cap; index++) {
        if (!busy[index]) {
          busy[index] = true
          return index
        }
      }
      return -1
    }
    const release = slotIndex => {
      if (waiters.length > 0) {
        apply(arrayShift, waiters, [])(slotIndex)
      } else {
        busy[slotIndex] = false
      }
    }

    return async fn => {
      if (typeof fn !== 'function') failPool('`withSlot` takes a function')
      let slotIndex = takeFree()
      if (slotIndex === -1) {
        slotIndex = await new NativePromise(resolve => {
          waiters[waiters.length] = resolve
        })
      }
      const slot = names === null ? slotIndex : names[slotIndex]
      try {
        return await fn(slot)
      } finally {
        release(slotIndex)
      }
    }
  }

  const failDag = sentence => fail('`dag`: ' + sentence)
  globalThis.dag = async (items, lane, options = {}) => {
    if (!isArray(items)) failDag('takes a list of items')
    if (typeof lane !== 'function') failDag('takes a lane function')
    if (typeof options !== 'object' || options === null || isArray(options)) {
      failDag('options must be an object with `id` and `after`')
    }
    const optionKeys = keys(options)
    for (let index = 0; index < optionKeys.length; index++) {
      const key = optionKeys[index]
      if (options[key] === undefined) continue
      if (key !== 'id' && key !== 'after') {
        failDag('the options take `id` and `after`, not `' + key + '`')
      }
    }
    const getId = options.id === undefined
      ? item => (item == null ? undefined : item.id)
      : options.id
    const getAfter = options.after === undefined
      ? item => (item == null ? [] : (item.after ?? []))
      : options.after
    if (typeof getId !== 'function') failDag('`id` must be a function')
    if (typeof getAfter !== 'function') failDag('`after` must be a function')

    const count = items.length
    const ownItems = []
    for (let index = 0; index < count; index++) ownItems[index] = items[index]
    const ids = []
    const indexById = new NativeMap()
    const afterLists = []
    for (let index = 0; index < count; index++) {
      const item = ownItems[index]
      const itemId = getId(item)
      if (typeof itemId !== 'string' || itemId.length === 0) {
        failDag('item ' + (index + 1) + ' has no text id')
      }
      if (apply(mapHas, indexById, [itemId])) {
        failDag('duplicate id `' + itemId + '`')
      }
      apply(mapSet, indexById, [itemId, index])
      ids[index] = itemId
      const rawAfter = getAfter(item)
      if (!isArray(rawAfter)) {
        failDag('`' + itemId + '` `after` is not a list')
      }
      const copy = []
      for (let dep = 0; dep < rawAfter.length; dep++) copy[dep] = rawAfter[dep]
      afterLists[index] = copy
    }

    const depsOf = []
    const dependents = []
    const inDegree = []
    for (let index = 0; index < count; index++) {
      dependents[index] = []
      inDegree[index] = 0
    }
    for (let index = 0; index < count; index++) {
      const raw = afterLists[index]
      const resolved = []
      for (let dep = 0; dep < raw.length; dep++) {
        const depId = raw[dep]
        if (typeof depId !== 'string' || !apply(mapHas, indexById, [depId])) {
          failDag('`' + ids[index] + '` depends on unknown id `' + NativeString(depId) + '`')
        }
        const target = apply(mapGet, indexById, [depId])
        resolved[dep] = target
        dependents[target][dependents[target].length] = index
        inDegree[index]++
      }
      depsOf[index] = resolved
    }

    const ready = []
    for (let index = 0; index < count; index++) {
      if (inDegree[index] === 0) ready[ready.length] = index
    }
    for (let head = 0; head < ready.length; head++) {
      const nextList = dependents[ready[head]]
      for (let pos = 0; pos < nextList.length; pos++) {
        const nextNode = nextList[pos]
        inDegree[nextNode]--
        if (inDegree[nextNode] === 0) ready[ready.length] = nextNode
      }
    }
    if (ready.length < count) {
      let cur = 0
      while (inDegree[cur] === 0) cur++
      const seen = new NativeSet()
      while (!apply(setHas, seen, [cur])) {
        apply(setAdd, seen, [cur])
        const deps = depsOf[cur]
        for (let dep = 0; dep < deps.length; dep++) {
          if (inDegree[deps[dep]] > 0) {
            cur = deps[dep]
            break
          }
        }
      }
      failDag('cycle involving `' + ids[cur] + '`')
    }

    const records = []
    for (let pos = 0; pos < ready.length; pos++) {
      const index = ready[pos]
      const item = ownItems[index]
      const deps = depsOf[index]
      records[index] = settle(async () => {
        const depValues = []
        for (let dep = 0; dep < deps.length; dep++) {
          const outcome = await records[deps[dep]]
          if (!outcome.ok) throw outcome.error
          depValues[dep] = outcome.value
        }
        return await lane(item, depValues)
      })
    }
    return runAll(records)
  }

  // `cases` decides on `watch` and `reads` alone, so a case reads true just when a watch would
  // fire on it. Its own checks throw before any call, worded as `ms` and `reads` word theirs.
  // Each body has its own, over the `watch` and `now` its calls are made through.
  const { ms, reads } = globalThis
  const { slice } = String.prototype
  const { ceil } = Math
  const failCases = sentence => fail('`cases`: ' + sentence)
  const failPoll = sentence => fail('`poll`: ' + sentence)
  const only = (failWith, object, names, sentence) => {
    for (const key in object) {
      if (object[key] === undefined) continue
      if (key !== names[0] && key !== names[1] && key !== names[2]) {
        failWith(sentence + ', not `' + key + '`')
      }
    }
  }
  // What `ms` or `reads` gives for `text`, or its reason without the name the engine puts first.
  const parsed = (failWith, name, read, text, at) => {
    try {
      return read(text)
    } catch (error) {
      failWith(at + ': ' + apply(slice, error.message, [name.length + 4]))
    }
  }
  const duration = (failWith, text, at) => typeof text === 'string'
    ? parsed(failWith, 'ms', ms, text, at)
    : failWith(at + ': a duration is text, such as `30m`')
  // A watch or sleep counts its remaining time in whole seconds: rounded up, so it never stops
  // early.
  const seconds = left => (left > 0 ? ceil(left / 1000) : 0) + 's'
  const casesOf = (watch, now) => async (list, options = {}) => {
    if (!isArray(list) || list.length === 0) failCases('takes a list of one or more cases')
    only(failCases, options, ['label', 'cwd', 'timeout'], 'the options take `label`, `cwd`, and `timeout`')
    const { label, cwd, timeout } = options
    const total = timeout === undefined ? undefined : duration(failCases, timeout, '`timeout`')
    // Taken whole here, so a script that edits its list mid-call changes nothing.
    const own = []
    let outcomes = 0
    for (let index = 0; index < list.length; index++) {
      const one = list[index]
      const at = 'case ' + (index + 1)
      if (typeof one !== 'object' || one === null || typeof one.when !== 'string') {
        failCases(at + ' has no `when` condition')
      }
      only(failCases, one, ['when', 'outcome', 'for'], at + ' takes `when`, `outcome`, and `for`')
      parsed(failCases, 'reads', when => reads(when, {}), one.when, at + ' `when`')
      if (one.outcome !== undefined) outcomes++
      else if (one.for !== undefined) {
        failCases(at + ' has `for` but no `outcome`: a waiting case has nothing to hold')
      }
      own[index] = {
        when: one.when,
        outcome: one.outcome,
        hold: one.for,
        lasts: one.for === undefined ? undefined : duration(failCases, one.for, at + ' `for`'),
      }
    }
    if (outcomes === 0) failCases('no case has an `outcome`, so none can win')

    // Fires on an outcome case while no waiting case before it reads true.
    let any = ''
    for (let index = 0; index < own.length; index++) {
      if (own[index].outcome === undefined) continue
      let waits = ''
      for (let before = 0; before < index; before++) {
        if (own[before].outcome === undefined) waits += ' && !(' + own[before].when + ')'
      }
      any += (any ? ' || ' : '') +
        (waits ? '((' + own[index].when + ')' + waits + ')' : '(' + own[index].when + ')')
    }
    // Fires once case `index` reads false or a case before it reads true: an unread key fires
    // nothing, so a hold runs on through it.
    const broken = index => {
      let before = ''
      for (let earlier = 0; earlier < index; earlier++) {
        before += (before ? ' || ' : '') + '(' + own[earlier].when + ')'
      }
      const when = own[index].when
      return before ? '!((' + when + ') && !(' + before + '))' : '!(' + when + ')'
    }
    // The first case that reads true, which on readings the watch of `any` fired on is an
    // outcome case.
    const winner = readings => {
      for (let index = 0; index < own.length; index++) {
        if (reads(own[index].when, readings) !== true) continue
        if (own[index].outcome !== undefined) return index
        break
      }
      failCases('the watch fired on readings no outcome case reads true on')
    }
    // The milliseconds left before the deadline, which the first look sets; `Infinity` without one.
    let deadline
    const left = async () => {
      if (total === undefined) return Infinity
      const at = await now()
      if (deadline === undefined) deadline = at + total
      return deadline - at
    }
    const look = async () => {
      const time = await left()
      const limit = time === Infinity ? undefined : seconds(time)
      return watch({ when: any, label, cwd, timeout: limit })
    }

    // A held case counts once its hold ran out and the look after it still has it win.
    let read = await look()
    for (;;) {
      const index = winner(read.readings)
      const { outcome, hold, lasts } = own[index]
      if (hold === undefined) return { outcome, readings: read.readings }
      const time = await left()
      const fits = lasts <= time
      let kept = false
      try {
        await watch({ when: broken(index), label, cwd, timeout: fits ? hold : seconds(time) })
      } catch (failure) {
        if (failure.cause !== 'timeout' || !fits) throw failure
        kept = true
      }
      read = await look()
      if (kept && winner(read.readings) === index) return { outcome, readings: read.readings }
    }
  }

  // `poll` calls `probe()` until `until(result)` is true, sleeping `every` between misses. With a
  // `timeout`, the first `now` call sets one deadline for the whole call (and names the failure's
  // `step` so resume re-runs the whole `poll` with a fresh deadline), each miss reads `now` and
  // cuts the last sleep to what is left (rounded up to whole seconds), and running out throws a
  // `timeout` failure `onCause` catches.
  const pollOf = (nowCall, sleep) => async (probe, options) => {
    if (typeof probe !== 'function') failPoll('takes a probe function')
    if (typeof options !== 'object' || options === null || isArray(options)) {
      failPoll('takes an options object with `until` and `every`')
    }
    only(
      failPoll,
      options,
      ['until', 'every', 'timeout'],
      'the options take `until`, `every`, and `timeout`',
    )
    const until = apply(hasOwnProperty, options, ['until']) ? options.until : undefined
    const every = apply(hasOwnProperty, options, ['every']) ? options.every : undefined
    const timeout = apply(hasOwnProperty, options, ['timeout']) ? options.timeout : undefined
    if (typeof until !== 'function') failPoll('`until` must be a function')
    const interval = duration(failPoll, every, '`every`')
    const total = timeout === undefined ? undefined : duration(failPoll, timeout, '`timeout`')

    let deadline
    let firstStep
    if (total !== undefined) {
      const start = nowCall()
      firstStep = apply(hasOwnProperty, start, ['step']) ? start.step : undefined
      deadline = (await start.promise) + total
    }
    for (;;) {
      const result = await probe()
      if (until(result)) return result
      if (total === undefined) {
        await sleep(every)
        continue
      }
      const at = await nowCall().promise
      const left = deadline - at
      if (left <= 0) {
        const fields = {
          block: null,
          cause: 'timeout',
          reason: 'poll ran past its timeout of ' + timeout,
        }
        if (firstStep !== undefined) fields.step = firstStep
        throw makeFailure(fields)
      }
      await sleep(interval <= left ? every : seconds(left))
    }
  }
  const link = (promise, settled, failed) => { apply(then, promise, [settled, failed]) }
  const invoke = fn => {
    try {
      return apply(nativeResolve, NativePromise, [apply(fn, undefined, [])])
    } catch (error) {
      return apply(nativeReject, NativePromise, [error])
    }
  }
  const afterEval = (evalPromise, getDefault, notFunction) =>
    apply(then, evalPromise, [() => {
      const fn = getDefault()
      if (typeof fn !== 'function') fail(notFunction)
      return apply(fn, undefined, [])
    }])

  const makeFailure = fields => assign(new NativeError(fields.reason), fields)

  globalThis.describe = value => {
    if (typeof value !== 'object' || value === null) {
      return { reason: NativeString(value) }
    }
    const out = {}
    const names = keys(value)
    for (let index = 0; index < names.length; index++) {
      const key = names[index]
      if (key !== 'stdout') {
        defineProperty(out, key, {
          value: value[key],
          enumerable: true,
          writable: true,
          configurable: true,
        })
      }
    }
    const hasReason = apply(hasOwnProperty, out, ['reason']) && out.reason != null
    if (!hasReason && value.message !== undefined) {
      out.reason = value.message
    }
    return out
  }

  const briefOf = read => (path, data) => {
    const text = read(path)
    if (data === undefined) return text
    const formatted = apply(jsonStringify, NativeJson, [data, null, 2])
    if (formatted === undefined) {
      fail('`brief`: `data` did not serialize to JSON')
    }
    return text + '\n\n' + formatted
  }

  const failCheck = sentence => fail('`check`: ' + sentence)
  const checkOf = runCheck => async (path, words, options) => {
    if (typeof path !== 'string') {
      failCheck('takes a path as text')
    }
    if (!isArray(words)) {
      failCheck('takes words as a list of text and finite numbers')
    }
    const wordList = []
    for (let index = 0; index < words.length; index++) {
      const word = words[index]
      if (typeof word === 'string') {
        wordList[index] = word
      } else if (typeof word === 'number' && isFiniteNumber(word)) {
        wordList[index] = NativeString(word)
      } else {
        failCheck('word ' + (index + 1) + ' must be text or a finite number')
      }
    }
    if (typeof options !== 'object' || options === null || isArray(options)) {
      failCheck('takes an options object with `outcomes`')
    }
    if (apply(hasOwnProperty, options, ['command']) && options.command !== undefined) {
      failCheck('options do not take `command`')
    }
    const rawOutcomes = apply(hasOwnProperty, options, ['outcomes']) ? options.outcomes : undefined
    if (!isArray(rawOutcomes) || rawOutcomes.length === 0) {
      failCheck('`outcomes` must be a list of one or more text names')
    }
    const outcomes = []
    for (let index = 0; index < rawOutcomes.length; index++) {
      const name = rawOutcomes[index]
      if (typeof name !== 'string' || name.length === 0) {
        failCheck('outcome ' + (index + 1) + ' must be non-empty text')
      }
      outcomes[index] = name
    }
    const shellOptions = {}
    const names = keys(options)
    for (let index = 0; index < names.length; index++) {
      const key = names[index]
      if (key !== 'outcomes' && key !== 'command') {
        defineProperty(shellOptions, key, {
          value: options[key],
          enumerable: true,
          writable: true,
          configurable: true,
        })
      }
    }
    const call = runCheck(path, wordList, shellOptions)
    const result = await call.promise
    const output = result && typeof result.output === 'string' ? result.output : undefined
    const code = result && typeof result.code === 'number' ? result.code : undefined
    const suffix = output ? ` (output: ${output})` : ''
    const failInvalid = (reason, stdout) => {
      const fields = {
        block: 'shell',
        cause: 'invalid',
        reason: `${reason}${suffix}`,
        step: call.step,
      }
      if (code !== undefined) fields.code = code
      if (stdout !== undefined) fields.stdout = stdout
      if (output !== undefined) fields.output = output
      throw makeFailure(fields)
    }
    if (typeof result !== 'object' || result === null || typeof result.stdout !== 'string') {
      failInvalid('check stdout is not text')
    }
    let parsed
    try {
      parsed = apply(jsonParse, NativeJson, [result.stdout])
    } catch (error) {
      const detail = error && typeof error.message === 'string'
        ? error.message
        : NativeString(error)
      failInvalid(`check stdout is not JSON: ${detail}`, result.stdout)
    }
    if (typeof parsed !== 'object' || parsed === null || isArray(parsed)) {
      failInvalid('check stdout is not a JSON object', result.stdout)
    }
    if (!apply(hasOwnProperty, parsed, ['outcome']) || typeof parsed.outcome !== 'string') {
      failInvalid('check stdout has no text `outcome`', result.stdout)
    }
    let matched = false
    for (let index = 0; index < outcomes.length; index++) {
      if (outcomes[index] === parsed.outcome) {
        matched = true
        break
      }
    }
    if (!matched) {
      failInvalid(
        `check outcome \`${parsed.outcome}\` is not one of ${oxford(outcomes)}`,
        result.stdout,
      )
    }
    return parsed
  }

  return {
    fail: makeFailure,
    casesOf,
    pollOf,
    briefOf,
    checkOf,
    link,
    invoke,
    afterEval,
  }
})
