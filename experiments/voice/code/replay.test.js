import {test} from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {createSession, execute} from './sdk.js'

// Run the original model output on fresh IDs. Don't call a provider or replay arbitrary JS.
for (const file of ['1797813270159-simple','1797813250532-spawn','1797813232676-auto','1797813212237-combo']) {
  test('recorded Gemini script '+file, {timeout:1500}, async () => {
    const url = new URL('./evidence/'+file+'.jsonl', import.meta.url)
    const events = readFileSync(url,'utf8').trim().split('\n').map(line=>JSON.parse(line))
    const event = name => events.find(e=>e.event===name)
    const scenario = event('case').name
    assert.equal(event('case').helper,'mock')
    assert.equal(event('score').ok,true)
    assert.equal(events.filter(e=>e.event==='voice.code').length,1)
    const finished = Promise.withResolvers()
    const {api,id,state} = createSession(async (_job,fixture)=>fixture,(kind,data)=>{
      if (kind==='done'||kind==='failed') finished.resolve(data)
    })
    const result = await execute(event('voice.code').source,api)
    if (scenario==='simple') {
      assert.equal(state.screen,'settings')
      assert.equal(state.tasks.length,0)
      return
    }
    assert.equal(state.screen,scenario==='combo'?id:'home')
    assert.equal(state.tasks.length,1)
    assert.equal(state.tasks[0].context.chatId,id)
    assert.equal(state.tasks[0].task,event('mock.received').task)
    assert.equal(result.status,'queued')
    assert.equal(event('tool').value.id,event('context.result').id)
    assert.deepEqual(await finished.promise,{id:result.id,answer:event('context.result').answer})
    const reply = events.filter(e=>e.event==='turn').at(-1)
    assert.ok(reply.bytes>0 && reply.ms>event('context.result').ms)
    assert.match(reply.output,/омск/i)
    assert.match(reply.output,/пятниц/i)
  })
}
