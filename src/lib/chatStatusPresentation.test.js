import test from 'node:test';
import assert from 'node:assert/strict';
import { groupChatActivities, chatPhaseStatusLabel as label } from './chatStatusPresentation.js';

const user = { type:'user', iri:'u' };
const action = (iri, name = 'search') => ({
	type:'tool_use', iri, reasoning:'private', tool_calls:[{ name, duration_ms:20, result:iri }]
});
const answer = { type:'text', iri:'a', text:'Resposta', generation_duration_ms:620 };
const f = action('f'), g = action('g', 'delegate_task');
const receipt = { type:'text', iri:'r', is_task_receipt:true, text:'Retorno' };

test('status is scoped to the real phase and never echoes a raw command', () => {
	assert.equal(label('Waiting for response...'), 'Pensando');
	assert.equal(label('Compacting history...'), 'Organizando a conversa');
	assert.equal(label('delegate_task','tool'), 'Encaminhando ao especialista');
	assert.equal(label('describe_class','tool'), 'Consultando a estrutura');
	assert.equal(label('internal_v37','tool'), 'Executando uma etapa');
	assert.equal(label('Preparing retry...'), 'Tentando novamente');
	assert.equal(label('Consultando subconsciente...'), 'Buscando contexto');
	assert.equal(label('Processando imagens...'), 'Lendo imagens');
	assert.equal(label('Retomando...'), 'Retomando a conversa');
});

test('preserves order, results, errors and response metrics without mutating replay data', () => {
	const batch = {...g, tool_calls:[...g.tool_calls,{name:'describe_class',is_error:true,result:'falhou'}]};
	const source = [user,f,batch,answer];
	const before = JSON.stringify(source);
	const view = groupChatActivities(source);
	assert.equal(view.length,2);
	assert.equal(view[1].generation_duration_ms,620);
	assert.equal(view[1].text,answer.text);
	assert.deepEqual(view[1].activities,[...f.tool_calls,...batch.tool_calls]);
	assert.deepEqual(view[1].activityThoughts,['private','private']);
	assert.equal(JSON.stringify(source),before);
	assert.deepEqual(groupChatActivities(JSON.parse(before)),view);
});

test('while active, wait for persisted answer; cancellation, retry and next request stay separate', () => {
	const stream = {...answer,iri:'__streaming__'};
	assert.deepEqual(groupChatActivities([user,f,stream],{},true),[user,stream]);
	assert.deepEqual(groupChatActivities([user,f],{},true),[user]);
	const second = {...user,iri:'u2'};
	const interrupted = groupChatActivities([user,f,second,g,answer]);
	assert.equal(interrupted[1].type,'activity');
	assert.deepEqual(interrupted[1].activities,f.tool_calls);
	assert.deepEqual(interrupted.at(-1).activities,g.tool_calls);
	assert.equal(groupChatActivities([user,f],{},false)[1].type,'activity');
	assert.deepEqual(groupChatActivities([user,g,answer])[1].activities,g.tool_calls);
});

test('never attach pending calls to another objective, unknown turn or asynchronous receipt', () => {
	const links={u:['A','B'],f:['B','A'],a:['A','B'],r:['C']};
	const result = groupChatActivities([user,f,receipt,answer],links);
	assert.equal(result[1],receipt);
	assert.deepEqual(result[2].activities,f.tool_calls);
	for (const seq of [[f,answer],[user,f,{...answer,turn_id:'other'}],
		[user,f,{...answer,text:''}],[user,f,receipt]]) {
		assert.deepEqual(groupChatActivities(seq).filter(u=>u.type==='activity').flatMap(u=>u.activities),f.tool_calls);
		assert.ok(!groupChatActivities(seq).some(u=>u.type==='text' && u.activities));
	}
	const split = groupChatActivities([user,f,answer],{...links,a:['C']});
	assert.equal(split[1].type,'activity');
	assert.equal(split.at(-1).activities,undefined);
});


test('a paused second operation preserves one receipt on Stop, reload and retry', () => {
	const frozen = { ...f, tool_calls:[{name:'delegate_task', result:'receipt-1', duration_ms:12}] };
	const next = { ...g, tool_calls:[{name:'search', result:null}] };
	const messages = [user, frozen, receipt, next];
	const snapshot = JSON.parse(JSON.stringify(messages));
	for (const live of [messages,snapshot]) {
		assert.deepEqual(groupChatActivities(live,{},true),[user,receipt]);
		const stopped = groupChatActivities(live);
		assert.equal(stopped.at(-1).type,'activity');
		assert.equal(stopped.at(-1).activities[0].result,'receipt-1');
		assert.equal(stopped.filter(m=>m.is_task_receipt).length,1);
	}
	const question = {type:'question',iri:'approval',question:'Deseja continuar?'};
	const view = groupChatActivities([...messages,question]);
	assert.equal(view.at(-1).type,'question');
	assert.equal(view.at(-1).activities.length,2);
	const done = groupChatActivities([...messages,{...question,answer:'sim'},answer]);
	assert.equal(done.at(-1).activities.length,2);
	assert.equal(done.filter(m=>m.is_task_receipt).length,1);
	assert.deepEqual(snapshot,messages);
});

// @ac foundation:AcceptanceCriterion_1780782291101
test('five tool actions use the real intent, not the technical stage', () => {
	const names = ['search', 'describe_individual', 'describe_individual', 'head_text_file', 'delegate_task'];
	const actions = [
		'Buscando o projeto V22', 'Detalhando o projeto V22', 'Lendo os objetivos do projeto V22',
		'Inspecionando o arquivo de planejamento V22', 'Delegando a organização das entregas V22'
	];
	for (const [i, name] of names.entries()) {
		assert.equal(label(name, 'tool', actions[i]), actions[i]);
		assert.equal(label('Waiting for response...', 'llm', actions[i]), 'Pensando');
	}
	assert.equal(label('internal_v37', 'tool', ''), 'Executando uma etapa');
	assert.equal(label('search', 'tool', null), 'Buscando informações');
	assert.equal(label('search', 'tool', 'search_iri(foo)'), 'Buscando informações');
});
