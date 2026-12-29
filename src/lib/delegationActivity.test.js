import test from 'node:test';
import assert from 'node:assert/strict';
import { delegatedTasks, activityPresentation, watchActivity } from './delegationActivity.js';
import { groupChatActivities } from './chatStatusPresentation.js';

const task = 'foundation:Task_111';
const child = 'foundation:AIConversation_1';
const call = (iri) => ({name:'delegate_task',result:JSON.stringify({success:true,result:{results:[{iri}]}})});
const active={ task, child, agent:'Analista', phase:'thinking', startedMs:1000 };

test('only successful, typed, distinct delegations in the same response are previews',()=>{
 const messages=groupChatActivities([
  {type:'user',iri:'u'},
  {type:'tool_use',iri:'t',tool_calls:[call(task),call(task),call('foundation:Task_222'),call('foundation:Objective_123'),{...call('foundation:Task_333'),is_error:true},{...call('foundation:Task_444'),name:'search'},{name:'delegate_task',result:'temp'}]},
  {type:'text',iri:'r',text:'Encaminhei.'}
 ]);
 assert.deepEqual(delegatedTasks(messages[1].activities),[task,'foundation:Task_222']);
 assert.deepEqual(delegatedTasks([{name:'delegate_task',result:'{"success":false}'}]),[]);
});
test('an idle parent is not an interrupted child. Only published action labels are eligible',()=>{
 const view=(phase,caption)=>activityPresentation({...active,phase,caption,reason:'private'},43100);
 assert.equal(view('accepted').label,'Encaminhada');
 assert.equal(view('queued').label,'Na fila');
 assert.equal(view('thinking').clock,'42 s');
 assert.equal(view('tool','Conferindo os dados').label,'Conferindo os dados');
 assert.equal(view('report').clock,'42 s');
 assert.equal(view('tool','describe_individual').label,'Executando uma etapa');
 for(const phase of ['checking','stepError','failed','cancelled','previous','blocked']) {
  assert.notEqual(view(phase).label,'Concluída');
  assert.equal(view(phase).label.includes('private'),false);
 }
 assert.equal(view('completed').clock,'');
 assert.equal(view('completed').label,'Concluída');
});
test('subscribe before snapshot, discard an old result, isolate simultaneous tasks and unmount',async()=>{
 const seen=[], reads=[];
 let onEvent, closed=false;
 const stop = watchActivity({task,conversation:'origin'}, a=>seen.push(a),{
  read:()=>new Promise(resolve=>reads.push(resolve)),
  listen:async cb=>{onEvent=cb;return ()=>{closed=true}}
 });
 const tick=()=>new Promise(r=>setTimeout(r,0));
 await tick();
 onEvent({task:'other',child:'other'});
 assert.equal(reads.length,1);
 onEvent({task,child});
 reads.shift()({...active,phase:'failed'});
 await tick();
 reads.shift()(active);
 await tick();
 assert.deepEqual(seen,[active]);
 stop();
 assert.ok(closed);
});

test('specialist conversation never infers interruption from a missing final or displays tool payloads', async()=>{
 const { specialistTranscript } = await import('./delegationActivity.js');
 const units=[{type:'tool_use',iri:'a',tool_calls:[call(task)],reasoning:'private'},{type:'text',iri:'b',text:'Confira os totais.',reasoning:'private'}];
 assert.deepEqual(specialistTranscript(units.slice(0,1)),[]);
 assert.deepEqual(specialistTranscript(units),[{type:'text',iri:'b',text:'Confira os totais.'}]);
});

test('eleven successful activities still pending are not an interruption after reload',async()=>{
 const { specialistTranscript }=await import('./delegationActivity.js');
 const turns=[2,2,7].map((n,i)=>({type:'tool_use',iri:'m'+i,
  tool_calls:Array.from({length:n},(_,j)=>({name:i<2&&j===0?'describe_class':'search',result:'{}',is_error:false}))}));
 assert.equal(turns.flatMap(x=>x.tool_calls).length,11);
 assert.equal(groupChatActivities(turns,{},false)[0].type,'activity');
 assert.deepEqual(specialistTranscript(turns),[]);
 assert.equal(activityPresentation(active,9000).label,'Pensando');
});
