import {test} from 'node:test'
import assert from 'node:assert/strict'
import {execute,createSession} from './sdk.js'

test('one code call can open a chat, queue the scoped worker and return before it runs', async()=>{
  const events=[]
  const {promise,resolve}=Promise.withResolvers()
  const {api,state,id}=createSession(async (job,messages)=>{
    assert.equal(job.context.chatId,id)
    return messages
  },(event,data)=>{
    events.push(event)
    if (event==='done'||event==='failed') resolve(data)
  })
  const result=await execute('const chat = await meisa.chats.find("Дима"); await meisa.ui.openChat(chat.id); return await meisa.agents.spawn({harness:"mock",task:"когда?",context:{chatId: chat.id}})',api)
  assert.equal(state.screen,id)
  assert.equal(result.status,'queued')
  assert.deepEqual(events,['screen','spawn'])
  assert.deepEqual(await promise,{id:result.id,answer:'Встреча назначена на пятницу в Омске.'})
  assert.deepEqual(events,['screen','spawn','done'])
})
test('reject unsupported syntax before running the first action',async()=>{
  const {api,state}=createSession(()=>{},()=>{})
  for (const code of ['process.exit()','fetch("x")','meisa.ui.constructor("x")','meisa.ui["openSettings"]()', 'while(true){}','const x = {__proto__: "x"}','meisa.ui.openSettings().constructor','import("node:fs")']) {
    await assert.rejects(execute('await meisa.ui.openSettings();'+code,api))
    assert.equal(state.screen,'home')
  }
})
test('unknown ids and harnesses do not spawn',async()=>{
  const {api,state,id}=createSession(()=>{},()=>{})
  for (const opts of [{harness:'mock',task:'x',context:{chatId:'fake'}},{harness:'shell',task:'x',context:{chatId:id}}])
    await assert.rejects(execute('await meisa.agents.spawn('+JSON.stringify(opts)+')',api))
  assert.equal(state.tasks.length,0)
})
test('worker has only scoped messages',async()=>{
  const api={'chats.messages':()=>['one']}
  assert.deepEqual(await execute('return await meisa.chats.messages()',api),['one'])
  await assert.rejects(execute('meisa.ui.openSettings()',api))
})

