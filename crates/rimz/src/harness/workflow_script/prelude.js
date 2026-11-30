// Runs once in each fresh context, after the engine's globals and before any module loads. It
// takes away what would let a replay take another path than the pass it replays (the clock, the
// time zone, randomness, the weak collections), and adds `pipeline`, `parallel`, and `describe`.
// It gives the engine the function that makes a call's failure the `Error` the script catches,
// the makers of each body's `cases` and `brief`, the `shell.json` parser wrapper, the runner of
// a module's default export, and the link from a called body's promise to what settles its call.
// Everything it calls once the script has run is taken here first, so a script that replaces
// `Reflect`, `Error`, `Object`, `Promise`, `JSON`, a block, or a prototype's method changes
// nothing it does.
(() => {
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
  const nativeAll = NativePromise.all
  const { then } = NativePromise.prototype
  const NativeArray = Array
  const { from: arrayFrom, isArray } = NativeArray

  const settle = async task => {
    try {
      return { ok: true, value: await task() }
    } catch (error) {
      return { ok: false, error }
    }
  }
  const runAll = async promises => {
    const settled = await apply(nativeAll, NativePromise, [promises])
    const values = []
    for (let index = 0; index < settled.length; index++) {
      if (!settled[index].ok) throw settled[index].error
      values[index] = settled[index].value
    }
    return values
  }
  globalThis.pipeline = (items, ...stages) => runAll(apply(arrayFrom, NativeArray, [
    items,
    (item, index) => settle(async () => {
      let value = item
      for (let stage = 0; stage < stages.length; stage++) {
        value = await stages[stage](value, item, index)
      }
      return value
    }),
  ]))
  globalThis.parallel = tasks => runAll(apply(arrayFrom, NativeArray, [tasks, settle]))

  // `cases` decides on `watch` and `reads` alone, so a case reads true just when a watch would
  // fire on it. Its own checks throw before any call, worded as `ms` and `reads` word theirs.
  // Each body has its own, over the `watch` and `now` its calls are made through.
  const { ms, reads } = globalThis
  const { slice } = String.prototype
  const { ceil } = Math
  const failCases = sentence => fail('`cases`: ' + sentence)
  const only = (object, names, sentence) => {
    for (const key in object) {
      if (key !== names[0] && key !== names[1] && key !== names[2]) {
        failCases(sentence + ', not `' + key + '`')
      }
    }
  }
  // What `ms` or `reads` gives for `text`, or its reason without the name the engine puts first.
  const parsed = (name, read, text, at) => {
    try {
      return read(text)
    } catch (error) {
      failCases(at + ': ' + apply(slice, error.message, [name.length + 4]))
    }
  }
  const duration = (text, at) => typeof text === 'string'
    ? parsed('ms', ms, text, at)
    : failCases(at + ': a duration is text, such as `30m`')
  // A watch counts its `timeout` in whole seconds: rounded up, so it never stops early.
  const seconds = left => (left > 0 ? ceil(left / 1000) : 0) + 's'
  const casesOf = (watch, now) => async (list, options = {}) => {
    if (!isArray(list) || list.length === 0) failCases('takes a list of one or more cases')
    only(options, ['label', 'cwd', 'timeout'], 'the options take `label`, `cwd`, and `timeout`')
    const { label, cwd, timeout } = options
    const total = timeout === undefined ? undefined : duration(timeout, '`timeout`')
    // Taken whole here, so a script that edits its list mid-call changes nothing.
    const own = []
    let outcomes = 0
    for (let index = 0; index < list.length; index++) {
      const one = list[index]
      const at = 'case ' + (index + 1)
      if (typeof one !== 'object' || one === null || typeof one.when !== 'string') {
        failCases(at + ' has no `when` condition')
      }
      only(one, ['when', 'outcome', 'for'], at + ' takes `when`, `outcome`, and `for`')
      parsed('reads', when => reads(when, {}), one.when, at + ' `when`')
      if (one.outcome !== undefined) outcomes++
      else if (one.for !== undefined) {
        failCases(at + ' has `for` but no `outcome`: a waiting case has nothing to hold')
      }
      own[index] = {
        when: one.when,
        outcome: one.outcome,
        hold: one.for,
        lasts: one.for === undefined ? undefined : duration(one.for, at + ' `for`'),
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

  const { assign, defineProperty, keys } = Object
  const { hasOwnProperty } = Object.prototype
  const NativeString = String
  const NativeJson = JSON
  const { parse: jsonParse, stringify: jsonStringify } = NativeJson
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

  const shellJson = (promise, step) =>
    apply(then, promise, [result => {
      const output = result && typeof result.output === 'string' ? result.output : undefined
      const code = result && typeof result.code === 'number' ? result.code : undefined
      const suffix = output ? ` (output: ${output})` : ''
      if (typeof result !== 'object' || result === null || typeof result.stdout !== 'string') {
        const fields = {
          block: 'shell',
          cause: 'invalid',
          reason: `shell stdout is not text${suffix}`,
          step,
        }
        if (code !== undefined) fields.code = code
        if (output !== undefined) fields.output = output
        throw makeFailure(fields)
      }
      try {
        return apply(jsonParse, NativeJson, [result.stdout])
      } catch (error) {
        const detail = error && typeof error.message === 'string'
          ? error.message
          : NativeString(error)
        const fields = {
          block: 'shell',
          cause: 'invalid',
          reason: `shell stdout is not JSON: ${detail}${suffix}`,
          step,
        }
        if (code !== undefined) fields.code = code
        fields.stdout = result.stdout
        if (output !== undefined) fields.output = output
        throw makeFailure(fields)
      }
    }])

  return {
    fail: makeFailure,
    casesOf,
    briefOf,
    shellJson,
    link,
    invoke,
    afterEval,
  }
})()
