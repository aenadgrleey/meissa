import {parse} from 'acorn'
import {randomUUID} from 'node:crypto'

// Interpret only a closed subset. All names and syntax checked before the first effect.
export async function execute(source, api) {
  if (typeof source !== 'string' || !source.trim() || source.length > 2400) throw Error('Expected 1..2400 characters of JavaScript')
  const {body} = parse(source, {ecmaVersion: 2022, sourceType:'module', allowReturnOutsideFunction:true})
  const env = new Map(), vars = new Set()
  const error = node => { throw Error('Unsupported: '+source.slice(node.start,node.end).slice(0,100)) }
  let calls = 0
  function compile(node) {
    switch(node.type) {
      case 'AwaitExpression': return compile(node.argument)
      case 'Literal':
        if (typeof node.value === 'string') return () => node.value
        break
      case 'Identifier':
        if (vars.has(node.name)) return () => env.get(node.name)
        break
      case 'MemberExpression': {
        if (node.computed || node.optional || node.property.name !== 'id') break
        const get = compile(node.object)
        return async () => {
          const obj = await get()
          if (!obj || !Object.hasOwn(obj,'id')) throw Error('Expected object with id')
          return obj.id
        }
      }
      case 'ObjectExpression': {
        const fields = new Map()
        for (const p of node.properties) {
          if (p.type !== 'Property' || p.kind !== 'init' || p.computed || p.method) error(p)
          const k = p.key.name ?? p.key.value
          if (!['context','task','harness','chatId'].includes(k) || fields.has(k)) error(p)
          fields.set(k,compile(p.value))
        }
        return async () => {
          const out = Object.create(null)
          for (const [k,read] of fields) out[k] = await read()
          return out
        }
      }
      case 'CallExpression': {
        const c = node.callee
        if (node.optional || c.type !== 'MemberExpression' || c.computed || c.optional ||
            c.object.type !== 'MemberExpression' || c.object.computed || c.object.optional ||
            c.object.object.name !== 'meisa') break
        const key = c.object.property.name + '.' + c.property.name
        if (!Object.hasOwn(api,key) || ++calls > 6 || api[key].length !== node.arguments.length) break
        const args = node.arguments.map(compile)
        return async () => {
          const values = []
          for (const get of args) values.push(await get())
          return api[key](...values)
        }
      }
    }
    error(node)
  }
  const steps = body.map((s,i) => {
    if (s.type === 'VariableDeclaration' && s.kind === 'const' && s.declarations.length === 1) {
      const {id,init} = s.declarations[0]
      if (id.type !== 'Identifier' || id.name === 'meisa' || vars.has(id.name)) error(s)
      const get = compile(init)
      vars.add(id.name)
      return async () => { const x = await get(); env.set(id.name,x); return x }
    }
    if (s.type === 'ExpressionStatement') return compile(s.expression)
    if (s.type === 'ReturnStatement' && i === body.length-1 && s.argument) return compile(s.argument)
    error(s)
  })
  if (!calls) throw Error('No SDK call')
  let value
  for (const step of steps) value = await step()
  return value
}

export function createSession(worker, emit) {
  const chats = new Map([['Дима',randomUUID()],['Дина',randomUUID()]])
  const state = {screen:'home',tasks:[]}
  const id = chats.get('Дима')
  const checkChat = x => { if (![...chats.values()].includes(x)) throw Error('Unknown chatId, use chats.find') }
  function open(screen) {
    state.screen = screen
    emit('screen',{screen})
    return {screen}
  }
  const api = {
    'ui.openSettings': () => open('settings'),
    'chats.find': name => {
      if (!chats.has(name)) throw Error('Unknown chat name')
      return {id:chats.get(name)}
    },
    'ui.openChat': chatId => { checkChat(chatId); return open(chatId) },
    'agents.spawn': opts => {
      if (opts?.harness !== 'mock' || typeof opts.task !== 'string' || !opts.task.trim() || opts.task.length > 700 ||
          Object.keys(opts).sort().join() !== 'context,harness,task' || Object.keys(opts.context??{}).join() !== 'chatId')
        throw Error('Expected {harness:"mock",task:string,context:{chatId:string}}')
      checkChat(opts.context.chatId)
      if (state.tasks.length) throw Error('Only one task per test session')
      const job = {id:randomUUID(),...opts}
      state.tasks.push(job)
      emit('spawn',job)
      setImmediate(async () => {
        try {
          const fixture = opts.context.chatId === id
            ? 'Встреча назначена на пятницу в Омске.'
            : 'Встреча в Туле в понедельник.'
          const answer = await worker(job, fixture)
          emit('done',{id:job.id,answer})
        } catch(e) { emit('failed',{id:job.id,error:e.message}) }
      })
      return {id:job.id,status:'queued'}
    }
  }
  return {api,state,id}
}
