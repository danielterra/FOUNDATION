// @story foundation:UserStory_1796682443631
// @ac foundation:AcceptanceCriterion_1798545980410
// @ac foundation:AcceptanceCriterion_1798545980434
// @ac foundation:AcceptanceCriterion_1798545980447
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { canvasElementId, MAX_CANVAS_SCALE, MIN_CANVAS_SCALE } from '../../utils/canvasCamera.js';

const source = readFileSync(new URL('./WidgetManager.svelte', import.meta.url), 'utf8');
function handler(name) {
  const match = source.match(new RegExp('^  (?:async )?function '+name+'\\([\\s\\S]*?^  }', 'm'));
  if (!match) throw Error('missing '+name);
  return match[0];
}

function board(scale) {
  const methods = ['handleWidgetAdded','scheduleWidgetPlacement','placeWidgetNearCenter',
    'focusWidget','startCanvasPan','stopDrag','restoreFromMinimized','zoomAt'];
  if (source.includes('function applyWidgetFocus(')) methods.push('applyWidgetFocus');
  return new Function('canvasElementId','MAX_CANVAS_SCALE','MIN_CANVAS_SCALE', `
    let widgets=[], activeBlackboardIri='board', camera={x:-4,y:20,scale:${scale}},
      pendingFocus=null, managerDestroyed=false, draggedGroupId=null, draggedWidget=null,
      panningCanvas=false, panStart=null, topZIndex=10, widgetAnnouncement, widgetLoadRequestId=0,
      activeWidgetLoad=null, widgetPlacementQueue=Promise.resolve();
    const pendingWidgetPlacements=new Set(), pendingWidgetSnapshotEvents=new Map(), frames=[], writes=[],
      entityResolutionByIri=new Map(), pendingEntityOpens=new Set(), entityOpenKey=()=>0,
      BASE_WIDGET_Z_INDEX=10, MAX_WIDGET_Z_INDEX=999, tick=async()=>{}, bringToFront=()=>{},
      requestAnimationFrame=f=>frames.push(f), getComputedStyle=()=>({getPropertyValue:()=>24}),
      invoke=async()=>{}, writeWidgetPosition=async(id,p)=>writes.push([id,p]),
      canvasElement={clientWidth:900,clientHeight:600,
        getBoundingClientRect:()=>({left:0,top:0,width:900,height:600}),
        querySelectorAll:()=>widgets.map(w=>({dataset:w.widget_type==='widget_group'?{widgetGroupId:w.id}:{widgetId:w.id},
          offsetWidth:320,offsetHeight:160}))};
    function moveWidget(id,position){widgets.find(w=>w.id===id).position=position}
    ${methods.map(handler).join('\n')}
    return {
      add(id,extra={}) {handleWidgetAdded({payload:{id,blackboard_iri:'board',widget_type:'ai_conversation',
        window_state:'normal',entity_id:'conv'+id,position:{x:0,y:0},...extra}})},
      async flush(){await widgetPlacementQueue;await tick();while(frames.length){frames.shift()();await tick()}},
      get camera(){return camera}, get writes(){return writes},
      get items(){return widgets}, position(id){return widgets.find(w=>w.id===id).position},
      centered(id){const p=this.position(id);return camera.x+(p.x+160)*camera.scale===450 && camera.y+(p.y+80)*camera.scale===300},
      pan(){startCanvasPan({target:{closest:()=>false},button:1,preventDefault(){}})},
      stop(){stopDrag({})}, zoom(s){zoomAt(450,300,s)}, restore(id){restoreFromMinimized(id,true)}
    }
  `)(canvasElementId, MAX_CANVAS_SCALE, MIN_CANVAS_SCALE);
}

for (const scale of [0.1,0.4,1]) test('new widgets center at full scale from '+scale,async()=>{
  const b=board(scale);
  b.add('old',{already_existed:true});await b.flush();
  const old={...b.position('old')};
  b.add('conversation');await b.flush();
  assert.equal(b.camera.scale,1);assert.ok(b.centered('conversation'));
  assert.deepEqual(b.position('old'),old);
  assert.deepEqual(b.writes.map(([id])=>id),['conversation']);
});
test('one focus for the last arrival, no movement on duplicate, other board or update',async()=>{
  const b=board(0.4);
  b.add('first');b.add('second');b.add('last',{widget_type:'widget_group'});await b.flush();
  assert.equal(b.items.length,3);assert.ok(b.centered('last'));
  assert.equal(new Set(b.items.map(w=>w.position.x)).size,3);
  b.zoom(0.4);const before=b.camera;
  b.add('first');b.add('other',{blackboard_iri:'elsewhere'});await b.flush();
  assert.equal(b.camera,before);assert.equal(b.items.length,3);
  b.add('first',{already_existed:true});await b.flush();
  assert.ok(b.centered('first'));assert.equal(b.camera.scale,0.4);
  b.items[1].window_state='minimized';b.restore('second');await b.flush();
  assert.equal(b.camera.scale,0.4);assert.ok(b.centered('second'));
});
test('a gesture in progress defers focus and a newer gesture supersedes it',async()=>{
  const b=board(0.4);b.pan();const before=b.camera;
  b.add('one');await b.flush();assert.equal(b.camera,before);
  b.stop();await b.flush();assert.equal(b.camera.scale,1);assert.ok(b.centered('one'));
  b.add('two');b.zoom(0.3);const requested=b.camera;await b.flush();assert.equal(b.camera,requested);
});
