(host => {
  const { apply, construct } = Reflect
  const NativeError = Error
  const NativeTypeError = TypeError
  const NativePromise = Promise
  const NativeDate = Date
  const NativeMap = Map
  const NativeArray = Array
  const NativeString = String
  const { get: mapGet, set: mapSet, has: mapHas } = NativeMap.prototype
  const { isArray } = NativeArray
  const { isInteger } = Number
  const {
    create: createObject,
    freeze,
    isFrozen,
    getOwnPropertyNames,
    getOwnPropertyDescriptor,
    getPrototypeOf,
    defineProperty,
    keys: objectKeys,
  } = Object
  const NativeObjectPrototype = Object.prototype
  const { hasOwnProperty: hasOwn } = NativeObjectPrototype
  const MAX_LIMIT = 4294967295
  const { stringify: jsonStringify } = JSON
  const { trim, startsWith, slice } = NativeString.prototype

  const fail = sentence => {
    throw new NativeError(sentence)
  }
  const refuse = sentence => () => {
    const err = new NativeError(sentence)
    host.refusedGlobal(sentence, typeof err.stack === 'string' ? err.stack : '')
    throw err
  }
  const noClock = refuse('launch middleware has no clock: use `ctx.now`')
  const noZone = sentence => refuse(`launch middleware has no time zone: ${sentence}`)

  const proto = NativeDate.prototype
  const { getTime, valueOf } = proto
  const nativeParse = NativeDate.parse
  const byParts = noZone('build a date from its parts with `new Date(Date.UTC(year, month, ...))`')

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
      if (
        names[index] === text[at] &&
        names[index + 1] === text[at + 1] &&
        names[index + 2] === text[at + 2]
      ) {
        return true
      }
    }
    return false
  }
  const iso = text => {
    let at = 4
    if (text[0] === '+' || text[0] === '-') {
      if (!digits(text, 1, 6) || (text[0] === '-' && number(text, 1, 6) === 0)) return null
      at = 7
    } else if (!digits(text, 0, 4)) {
      return null
    }
    if (at === text.length) return text
    if (text[at] !== '-' || !field(text, at + 1, 1, 12)) return null
    at += 3
    if (at === text.length) return text
    if (text[at] !== '-' || !field(text, at + 1, 1, 31)) return null
    at += 3
    if (at === text.length) return text
    if (text[at] !== 'T' || !clock(text, at + 1)) return null
    at += 6
    let fracStart = -1
    let fracEnd = -1
    if (text[at] === ':') {
      if (!field(text, at + 1, 0, 59)) return null
      at += 3
      if (text[at] === '.') {
        fracStart = at + 1
        let end = fracStart
        while (end < fracStart + 9 && digits(text, end, 1)) end++
        if (end === fracStart) return null
        fracEnd = end
        at = end
      }
    }
    const hasZone =
      (text[at] === 'Z' && at + 1 === text.length) ||
      ((text[at] === '+' || text[at] === '-') && clock(text, at + 1) && at + 6 === text.length)
    if (!hasZone) return null
    if (fracEnd - fracStart > 3) {
      return apply(slice, text, [0, fracStart + 3]) + apply(slice, text, [fracEnd])
    }
    return text
  }
  const utc = text =>
    text.length === 29 &&
    among('SunMonTueWedThuFriSat', text, 0) &&
    text[3] === ',' &&
    text[4] === ' ' &&
    field(text, 5, 1, 31) &&
    text[7] === ' ' &&
    among('JanFebMarAprMayJunJulAugSepOctNovDec', text, 8) &&
    text[11] === ' ' &&
    digits(text, 12, 4) &&
    text[16] === ' ' &&
    clock(text, 17) &&
    text[22] === ':' &&
    field(text, 23, 0, 59) &&
    text[25] === ' ' &&
    text[26] === 'G' &&
    text[27] === 'M' &&
    text[28] === 'T'
  const zoned = text => {
    const normalized = iso(text)
    if (normalized !== null) return normalized
    if (utc(text)) return text
    noZone(`give '${text}' its zone, such as \`Z\` or \`+02:00\``)()
  }

  function MiddlewareDate(...values) {
    if (new.target === undefined || values.length === 0) noClock()
    if (values.length > 1) byParts()
    let value = values[0]
    if (typeof value === 'string') {
      value = zoned(value)
    } else if (typeof value === 'function' || (typeof value === 'object' && value !== null)) {
      try {
        value = apply(getTime, value, [])
      } catch {
        fail('a date is built from milliseconds, a string with its zone, or another date')
      }
    }
    return construct(NativeDate, [value], new.target)
  }
  MiddlewareDate.prototype = proto
  MiddlewareDate.parse = text => {
    if (typeof text !== 'string') fail('a date is parsed from a string with its zone')
    return apply(nativeParse, NativeDate, [zoned(text)])
  }
  MiddlewareDate.UTC = NativeDate.UTC
  MiddlewareDate.now = noClock

  const hidden = value => ({ value, writable: true, configurable: true })
  defineProperty(proto, 'constructor', hidden(MiddlewareDate))
  defineProperty(globalThis, 'Date', hidden(MiddlewareDate))
  for (const part of [
    'Date',
    'Day',
    'FullYear',
    'Hours',
    'Milliseconds',
    'Minutes',
    'Month',
    'Seconds',
  ]) {
    for (const verb of part === 'Day' ? ['get'] : ['get', 'set']) {
      const name = verb + part
      defineProperty(
        proto,
        name,
        hidden(noZone(`use \`${verb}UTC${part}\` in place of \`${name}\``)),
      )
    }
  }
  for (const [name, utcName] of [
    ['getYear', 'getUTCFullYear'],
    ['setYear', 'setUTCFullYear'],
  ]) {
    if (name in proto) {
      defineProperty(proto, name, hidden(noZone(`use \`${utcName}\` in place of \`${name}\``)))
    }
  }
  defineProperty(
    proto,
    'getTimezoneOffset',
    hidden(noZone('every date is read in UTC, which has no offset')),
  )
  const asText = noZone('write a date as text with `toISOString` or `toUTCString`')
  for (const name of [
    'toString',
    'toDateString',
    'toTimeString',
    'toLocaleString',
    'toLocaleDateString',
    'toLocaleTimeString',
  ]) {
    defineProperty(proto, name, hidden(asText))
  }
  defineProperty(proto, Symbol.toPrimitive, {
    value(hint) {
      if (hint !== 'number') asText()
      return apply(valueOf, this, [])
    },
    configurable: true,
  })
  Math.random = refuse('launch middleware has no randomness')

  delete globalThis.WeakMap
  delete globalThis.WeakSet

  const FAULT_SENTINEL = freeze(new NativeError('middleware fault'))
  const OUTCOME_SENTINEL = freeze(new NativeError('middleware outcome'))
  const planMeta = new NativeMap()
  const outcomeTokens = new NativeMap()

  const deepFreeze = value => {
    if (value === null || (typeof value !== 'object' && typeof value !== 'function')) {
      return value
    }
    if (!isFrozen(value)) {
      freeze(value)
      const names = getOwnPropertyNames(value)
      for (let i = 0; i < names.length; i++) {
        const desc = getOwnPropertyDescriptor(value, names[i])
        if (desc !== undefined && 'value' in desc) {
          deepFreeze(desc.value)
        }
      }
    }
    return value
  }

  const copyStrings = list => {
    const out = []
    for (let i = 0; i < list.length; i++) {
      out[i] = list[i]
    }
    return out
  }

  const isNonEmptyString = value =>
    typeof value === 'string' && apply(trim, value, []).length > 0

  const isThenable = value => {
    if (value === null || (typeof value !== 'object' && typeof value !== 'function')) {
      return false
    }
    try {
      return typeof value.then === 'function'
    } catch {
      return false
    }
  }

  const isPromiseLike = value =>
    value instanceof NativePromise ||
    (apply(mapGet, outcomeTokens, [value]) === undefined &&
      apply(mapGet, planMeta, [value]) === undefined &&
      isThenable(value))

  const makePlan = (invId, planId, rawPlan) => {
    const frozen = deepFreeze(rawPlan)
    apply(mapSet, planMeta, [frozen, { invocationId: invId, planId }])
    return frozen
  }

  const formatLogValue = value => {
    if (typeof value === 'string') return value
    if (value === null || typeof value !== 'object') return NativeString(value)
    try {
      const encoded = jsonStringify(value)
      if (encoded !== undefined) return encoded
    } catch {}
    try {
      return NativeString(value)
    } catch {
      return '[object]'
    }
  }

  function reject(reason, fixes) {
    if (!isNonEmptyString(reason)) {
      throw new NativeTypeError('`reject` requires a non-empty string reason')
    }
    let copiedFixes = []
    if (fixes !== undefined) {
      if (!isArray(fixes)) {
        throw new NativeTypeError('`reject` fixes must be an array of strings')
      }
      for (let i = 0; i < fixes.length; i++) {
        if (typeof fixes[i] !== 'string') {
          throw new NativeTypeError('`reject` fixes must be an array of strings')
        }
        copiedFixes[i] = fixes[i]
      }
    }
    const token = freeze({ __rimz_outcome: 'reject' })
    apply(mapSet, outcomeTokens, [token, { kind: 'reject', reason, fixes: copiedFixes }])
    return token
  }

  function hold(reason, options) {
    if (!isNonEmptyString(reason)) {
      throw new NativeTypeError('`hold` requires a non-empty string reason')
    }
    if (options === null || typeof options !== 'object' || isArray(options)) {
      throw new NativeTypeError('`hold` requires an options object `{ key }`')
    }
    const ks = objectKeys(options)
    for (let i = 0; i < ks.length; i++) {
      if (ks[i] !== 'key') {
        throw new NativeTypeError(`\`hold\` received unknown option \`${ks[i]}\``)
      }
    }
    if (!isNonEmptyString(options.key)) {
      throw new NativeTypeError('`hold` requires a non-empty string `key`')
    }
    const token = freeze({ __rimz_outcome: 'hold' })
    apply(mapSet, outcomeTokens, [token, { kind: 'hold', reason, key: options.key }])
    return token
  }

  function note(plan, text) {
    if (typeof text !== 'string') {
      throw new NativeTypeError('`note` text must be a string')
    }
    const invId = host.currentInvocation()
    if (invId === 0) {
      throw new NativeError('`note` can only be called inside a middleware')
    }
    const meta = apply(mapGet, planMeta, [plan])
    if (meta === undefined) {
      throw new NativeTypeError('`note` expects a plan returned by `next`')
    }
    if (meta.invocationId !== invId) {
      throw new NativeError('`note` cannot annotate a plan from another invocation')
    }
    const res = host.addNote(invId, meta.planId, text)
    if (res.status === 'fault') throw FAULT_SENTINEL
    return makePlan(invId, res.planId, res.plan)
  }

  function label(plan, key) {
    if (typeof key !== 'string') {
      throw new NativeTypeError('`label` key must be a string')
    }
    const invId = host.currentInvocation()
    if (invId === 0) {
      throw new NativeError('`label` can only be called inside a middleware')
    }
    const meta = apply(mapGet, planMeta, [plan])
    if (meta === undefined) {
      throw new NativeTypeError('`label` expects a plan returned by `next`')
    }
    if (meta.invocationId !== invId) {
      throw new NativeError('`label` cannot label a plan from another invocation')
    }
    const res = host.addLabel(invId, meta.planId, key)
    if (res.status === 'fault') throw FAULT_SENTINEL
    if (res.status === 'type_error') throw new NativeTypeError(res.message)
    return makePlan(invId, res.planId, res.plan)
  }

  const readWindowOptions = (caller, options, allowReason) => {
    let reason = null
    let per = null
    if (options === undefined) return { reason, per }
    const shape = allowReason ? '{ reason, per }' : '{ per }'
    if (options === null || typeof options !== 'object' || isArray(options)) {
      throw new NativeTypeError(`\`${caller}\` options must be a plain object \`${shape}\``)
    }
    const optionsProto = getPrototypeOf(options)
    if (optionsProto !== null && optionsProto !== NativeObjectPrototype) {
      throw new NativeTypeError(`\`${caller}\` options must be a plain object \`${shape}\``)
    }
    const ks = objectKeys(options)
    for (let i = 0; i < ks.length; i++) {
      if (ks[i] !== 'per' && (!allowReason || ks[i] !== 'reason')) {
        throw new NativeTypeError(`\`${caller}\` received unknown option \`${ks[i]}\``)
      }
    }
    if (allowReason && apply(hasOwn, options, ['reason'])) {
      const rawReason = options.reason
      if (rawReason !== undefined) {
        if (!isNonEmptyString(rawReason)) {
          throw new NativeTypeError(`\`${caller}\` option \`reason\` must be a non-empty string`)
        }
        reason = rawReason
      }
    }
    if (apply(hasOwn, options, ['per'])) {
      const rawPer = options.per
      if (rawPer !== undefined) {
        if (typeof rawPer !== 'string') {
          throw new NativeTypeError(
            `\`${caller}\` option \`per\` must be a compact duration string from 1s to 30d (units s, m, h, d)`,
          )
        }
        per = rawPer
      }
    }
    return { reason, per }
  }

  function limit(plan, key, max, options) {
    if (typeof key !== 'string') {
      throw new NativeTypeError('`limit` key must be a string')
    }
    if (typeof max !== 'number' || !isInteger(max) || max < 0 || max > MAX_LIMIT) {
      throw new NativeTypeError('`limit` max must be an integer between 0 and 4294967295')
    }
    const { reason, per } = readWindowOptions('limit', options, true)
    const invId = host.currentInvocation()
    if (invId === 0) {
      throw new NativeError('`limit` can only be called inside a middleware')
    }
    const meta = apply(mapGet, planMeta, [plan])
    if (meta === undefined) {
      throw new NativeTypeError('`limit` expects a plan returned by `next`')
    }
    if (meta.invocationId !== invId) {
      throw new NativeError('`limit` cannot limit a plan from another invocation')
    }
    const res = host.addLimit(invId, meta.planId, key, max, reason, per)
    if (res.status === 'fault') {
      if (res.needsStack) {
        host.attachFaultStack((new NativeError()).stack || '')
      }
      throw FAULT_SENTINEL
    }
    if (res.status === 'latched') throw OUTCOME_SENTINEL
    if (res.status === 'type_error') throw new NativeTypeError(res.message)
    return makePlan(invId, res.planId, res.plan)
  }

  function log() {
    let line = ''
    for (let i = 0; i < arguments.length; i++) {
      if (i > 0) line += ' '
      line += formatLogValue(arguments[i])
    }
    if (!host.recordLog(line)) throw FAULT_SENTINEL
  }

  function attempt(fn) {
    if (typeof fn !== 'function') {
      throw new NativeTypeError('`attempt` takes a function')
    }
    const begin = host.beginAttempt()
    if (begin.status === 'fault') throw FAULT_SENTINEL
    if (begin.status === 'latched') throw OUTCOME_SENTINEL
    if (begin.status === 'no_invocation') {
      throw new NativeError('`attempt` can only be called inside a middleware')
    }
    const invId = begin.invId
    let returned
    let threw = false
    let thrownValue
    try {
      returned = apply(fn, undefined, [])
    } catch (err) {
      threw = true
      thrownValue = err
    }
    if (threw) {
      if (thrownValue === FAULT_SENTINEL) throw FAULT_SENTINEL
      if (thrownValue === OUTCOME_SENTINEL) {
        const taken = host.takeLatched()
        if (taken.status === 'ok') return deepFreeze(taken.value)
        throw FAULT_SENTINEL
      }
      host.recordThrow(invId, thrownValue)
      throw FAULT_SENTINEL
    }
    const after = host.checkAttemptReturn()
    if (after.status === 'fault') throw FAULT_SENTINEL
    if (isPromiseLike(returned)) {
      host.recordFault(invId, 'launch middleware must be synchronous and cannot return a promise', '')
      throw FAULT_SENTINEL
    }
    if (after.status === 'latched') return deepFreeze(after.value)
    const token = apply(mapGet, outcomeTokens, [returned])
    if (token !== undefined) {
      if (token.kind === 'reject') {
        return deepFreeze({ reject: { reason: token.reason, fixes: copyStrings(token.fixes) } })
      }
      return deepFreeze({ hold: { reason: token.reason, key: token.key } })
    }
    const meta = apply(mapGet, planMeta, [returned])
    if (meta !== undefined && meta.invocationId === invId) {
      return freeze({ plan: returned })
    }
    if (meta !== undefined) {
      host.recordFault(invId, '`attempt` callback returned a plan from another invocation', '')
      throw FAULT_SENTINEL
    }
    host.recordFault(
      invId,
      '`attempt` callback must return a plan from `next`, `reject(...)`, or `hold(...)`',
      '',
    )
    throw FAULT_SENTINEL
  }

  defineProperty(globalThis, 'reject', hidden(reject))
  defineProperty(globalThis, 'hold', hidden(hold))
  defineProperty(globalThis, 'note', hidden(note))
  defineProperty(globalThis, 'label', hidden(label))
  defineProperty(globalThis, 'limit', hidden(limit))
  defineProperty(globalThis, 'log', hidden(log))
  defineProperty(globalThis, 'attempt', hidden(attempt))

  const installLazyProperty = (target, propName, enumerable, read) => {
    let loaded = false
    let cached
    defineProperty(target, propName, {
      enumerable,
      configurable: false,
      get() {
        if (loaded) return cached
        const res = read(propName)
        if (res.status === 'fault') {
          if (res.needsStack) {
            host.attachFaultStack((new NativeError()).stack || '')
          }
          throw FAULT_SENTINEL
        }
        if (res.status === 'latched') throw OUTCOME_SENTINEL
        cached = deepFreeze(res.value)
        loaded = true
        return cached
      },
    })
  }

  const installDataObject = (target, names) => {
    const data = createObject(null)
    for (let i = 0; i < names.length; i++) {
      installLazyProperty(data, names[i], true, host.readData)
    }
    freeze(data)
    defineProperty(target, 'data', {
      value: data,
      enumerable: false,
      writable: false,
      configurable: false,
    })
  }

  const installReadingHelper = target => {
    const readingCache = new NativeMap()
    const readCached = (key, provider, account) => {
      const byProvider = apply(mapGet, readingCache, [key])
      if (byProvider === undefined) return undefined
      const byAccount = apply(mapGet, byProvider, [provider])
      if (byAccount === undefined) return undefined
      if (!apply(mapHas, byAccount, [account])) return undefined
      const hit = createObject(null)
      hit.value = apply(mapGet, byAccount, [account])
      return hit
    }
    const writeCached = (key, provider, account, value) => {
      let byProvider = apply(mapGet, readingCache, [key])
      if (byProvider === undefined) {
        byProvider = new NativeMap()
        apply(mapSet, readingCache, [key, byProvider])
      }
      let byAccount = apply(mapGet, byProvider, [provider])
      if (byAccount === undefined) {
        byAccount = new NativeMap()
        apply(mapSet, byProvider, [provider, byAccount])
      }
      apply(mapSet, byAccount, [account, value])
    }
    const reading = (key, options) => {
      if (typeof key !== 'string') {
        throw new NativeTypeError('`ctx.reading` requires a string key')
      }
      let provider = null
      let account = null
      if (options !== undefined) {
        if (options === null || typeof options !== 'object' || isArray(options)) {
          throw new NativeTypeError('`ctx.reading` options must be an object `{ provider, account }`')
        }
        const ks = objectKeys(options)
        for (let i = 0; i < ks.length; i++) {
          if (ks[i] !== 'provider' && ks[i] !== 'account') {
            throw new NativeTypeError(`\`ctx.reading\` received unknown option \`${ks[i]}\``)
          }
        }
        const rawProvider = options.provider
        if (rawProvider !== undefined) {
          if (typeof rawProvider !== 'string') {
            throw new NativeTypeError('`ctx.reading` option `provider` must be a string')
          }
          provider = rawProvider
        }
        const rawAccount = options.account
        if (rawAccount !== undefined) {
          if (typeof rawAccount !== 'string') {
            throw new NativeTypeError('`ctx.reading` option `account` must be a string')
          }
          account = rawAccount
        }
      }
      if (!apply(startsWith, key, ['window.'])) {
        provider = null
        account = null
      }
      const hit = readCached(key, provider, account)
      if (hit !== undefined) return hit.value
      const res = host.readReading(key, provider, account)
      if (res.status === 'fault') {
        if (res.needsStack) {
          host.attachFaultStack((new NativeError()).stack || '')
        }
        throw FAULT_SENTINEL
      }
      if (res.status === 'latched') throw OUTCOME_SENTINEL
      const frozen = deepFreeze(res.value)
      const canonKey = res.key !== undefined ? res.key : key
      const canonProvider = res.provider ?? null
      const canonAccount = res.account ?? null
      writeCached(key, provider, account, frozen)
      if (canonKey !== key || canonProvider !== provider || canonAccount !== account) {
        writeCached(canonKey, canonProvider, canonAccount, frozen)
      }
      return frozen
    }
    freeze(reading)
    defineProperty(target, 'reading', {
      value: reading,
      enumerable: false,
      writable: false,
      configurable: false,
    })
  }

  const installCountHelper = target => {
    const countCache = new NativeMap()
    const readCached = (key, per) => {
      const byPer = apply(mapGet, countCache, [key])
      return byPer === undefined ? undefined : apply(mapGet, byPer, [per])
    }
    const writeCached = (key, per, value) => {
      let byPer = apply(mapGet, countCache, [key])
      if (byPer === undefined) {
        byPer = new NativeMap()
        apply(mapSet, countCache, [key, byPer])
      }
      apply(mapSet, byPer, [per, value])
    }
    const count = (key, options) => {
      if (typeof key !== 'string') {
        throw new NativeTypeError('`ctx.count` requires a string key')
      }
      const { per } = readWindowOptions('ctx.count', options, false)
      const cached = readCached(key, per)
      if (cached !== undefined) return cached
      const res = host.readCount(key, per)
      if (res.status === 'fault') {
        if (res.needsStack) {
          host.attachFaultStack((new NativeError()).stack || '')
        }
        throw FAULT_SENTINEL
      }
      if (res.status === 'latched') throw OUTCOME_SENTINEL
      if (res.status === 'type_error') throw new NativeTypeError(res.message)
      writeCached(key, per, res.value)
      return res.value
    }
    freeze(count)
    defineProperty(target, 'count', {
      value: count,
      enumerable: false,
      writable: false,
      configurable: false,
    })
  }

  const runChain = (middlewares, initialReq, rawCtx, lazyProps, dataSources) => {
    if (rawCtx !== null && typeof rawCtx === 'object') {
      for (let i = 0; i < lazyProps.length; i++) {
        installLazyProperty(rawCtx, lazyProps[i], false, host.readProperty)
      }
      installDataObject(rawCtx, dataSources)
      installReadingHelper(rawCtx)
      installCountHelper(rawCtx)
    }
    const frozenCtx = deepFreeze(rawCtx)
    const frozenInitialReq = deepFreeze(initialReq)

    const runLayer = (index, reqObj) => {
      const entered = host.enter(index)
      if (entered.status === 'fault') throw FAULT_SENTINEL
      const invId = entered.invId

      const nextFn = nextReq => {
        if (host.currentInvocation() !== invId) {
          const stack = (new NativeError()).stack || ''
          host.recordFault(invId, '`next` cannot be called outside its own middleware invocation', stack)
          throw FAULT_SENTINEL
        }
        const before = host.beforeNext(invId, nextReq)
        if (before.status === 'fault') {
          if (before.needsStack) {
            host.attachFaultStack((new NativeError()).stack || '')
          }
          throw FAULT_SENTINEL
        }
        if (before.status === 'latched') throw OUTCOME_SENTINEL
        const cleanReq = deepFreeze(before.req)
        if (index + 1 < middlewares.length) {
          try {
            const innerPlanId = runLayer(index + 1, cleanReq)
            const adopted = host.adoptPlan(invId, innerPlanId)
            if (adopted.status === 'fault') throw FAULT_SENTINEL
            return makePlan(invId, adopted.planId, adopted.plan)
          } finally {
            host.afterNext(invId)
          }
        }
        try {
          const resolved = host.resolve(invId)
          if (resolved.status === 'fault') {
            if (resolved.needsStack) {
              host.attachFaultStack((new NativeError()).stack || '')
            }
            throw FAULT_SENTINEL
          }
          if (resolved.status === 'latched') throw OUTCOME_SENTINEL
          return makePlan(invId, resolved.planId, resolved.plan)
        } finally {
          host.afterNext(invId)
        }
      }

      let returned
      let threw = false
      let thrownValue
      try {
        returned = apply(middlewares[index], undefined, [reqObj, frozenCtx, nextFn])
      } catch (err) {
        threw = true
        thrownValue = err
      }

      if (threw) {
        if (thrownValue === FAULT_SENTINEL) {
          host.exit(invId)
          throw FAULT_SENTINEL
        }
        if (thrownValue === OUTCOME_SENTINEL) {
          const st = host.checkExit(invId)
          host.exit(invId)
          if (st === 'fault') throw FAULT_SENTINEL
          throw OUTCOME_SENTINEL
        }
        host.recordThrow(invId, thrownValue)
        host.exit(invId)
        throw FAULT_SENTINEL
      }

      const st = host.checkExit(invId)
      if (st === 'fault') {
        host.exit(invId)
        throw FAULT_SENTINEL
      }
      if (isPromiseLike(returned)) {
        host.recordFault(invId, 'launch middleware must be synchronous and cannot return a promise', '')
        host.exit(invId)
        throw FAULT_SENTINEL
      }
      if (st === 'latched') {
        host.exit(invId)
        throw OUTCOME_SENTINEL
      }

      const token = apply(mapGet, outcomeTokens, [returned])
      if (token !== undefined) {
        if (token.kind === 'reject') {
          host.latchReject(invId, token.reason, token.fixes)
        } else {
          host.latchHold(invId, token.reason, token.key)
        }
        host.exit(invId)
        throw OUTCOME_SENTINEL
      }
      const meta = apply(mapGet, planMeta, [returned])
      if (meta !== undefined && meta.invocationId === invId) {
        host.exit(invId)
        return meta.planId
      }
      if (meta !== undefined) {
        host.recordFault(invId, 'middleware returned a plan from another invocation', '')
        host.exit(invId)
        throw FAULT_SENTINEL
      }
      host.recordFault(
        invId,
        'middleware must return a plan from its own `next` call, `reject(...)`, or `hold(...)`',
        '',
      )
      host.exit(invId)
      throw FAULT_SENTINEL
    }

    const chainResult = (status, planId) => {
      const out = createObject(null)
      out.status = status
      if (planId !== undefined) out.planId = planId
      return out
    }

    try {
      const planId = runLayer(0, frozenInitialReq)
      return chainResult('plan', planId)
    } catch (err) {
      if (err === OUTCOME_SENTINEL) return chainResult('latched')
      if (err === FAULT_SENTINEL) return chainResult('fault')
      host.recordThrow(0, err)
      return chainResult('fault')
    }
  }

  return { runChain }
})
