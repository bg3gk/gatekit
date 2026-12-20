// Rust-generated Win64 onEvent producer; per-thread SPSC rings, shared atomic admission.
// Every allocation is rooted globally until Frida finishes unloading the script.
function nativeTrace(config, machine) {
  'use strict';
  const states=[], followed=new Map(), failures=[];
  const agentTid=Process.getCurrentThreadId();
  let code=null,budget=null,stopRecording=null,observer=null,timer=null,pump=null;
  let stopping=false,sent=0n,batches=0,allocated=0,scopeStart=ptr(0),scopeEnd=ptr(0);
  const u64=(p,offset)=>BigInt(p.add(offset).readU64().toString());
  const resources={code:null,budget:null,states};
  globalThis.__tadpoleNativeSinkResources=resources;
  function drain() {
    for(const entry of states) {
      const state=entry.memory;
      const head=u64(state,8);let tail=u64(state,16);
      if(head<tail || head-tail>BigInt(config.native_capacity))throw new Error('native ring invariant failed');
      while(tail<head) {
        const index=Number(tail&BigInt(config.native_capacity-1));
        const count=Math.min(Number(head-tail),4096,config.native_capacity-index);
        const bytes=entry.ring.add(index*32).readByteArray(count*32);
        // Copy before publishing the consumer tail; producer cannot overwrite this copy.
        tail+=BigInt(count);state.add(16).writeU64(uint64(tail.toString()));
        send({kind:'native_events',tid:entry.tid,generation:entry.generation,records:count,format:'tadpole-native-x64-v1'},bytes);
        sent+=BigInt(count);batches++;
      }
    }
  }
  function statistics() {
    let eligible=0n,overflow=0n,ignored=0n,published=0n,unexpected=0n,limited=0n,reentrant=0n,active=0;
    const threads=states.map(entry=>{
      const p=entry.memory;
      const row={tid:entry.tid,generation:entry.generation,accepted:entry.accepted,exited:entry.exited,
        published:u64(p,8).toString(),consumed:u64(p,16).toString(),eligible:u64(p,24).toString(),overflow:u64(p,32).toString(),ignored:u64(p,40).toString(),unexpected:u64(p,88).toString(),limit_discarded:u64(p,96).toString(),reentrant:u64(p,104).toString(),active:p.add(4).readU32()};
      eligible+=BigInt(row.eligible);overflow+=BigInt(row.overflow);ignored+=BigInt(row.ignored);published+=BigInt(row.published);unexpected+=BigInt(row.unexpected);limited+=BigInt(row.limit_discarded);reentrant+=BigInt(row.reentrant);active+=row.active;
      return row;
    });
    const admitted=budget===null?0n:u64(budget,0);
    return {eligible:eligible.toString(),overflow:overflow.toString(),ignored:ignored.toString(),published:published.toString(),admitted:admitted.toString(),drained:sent.toString(),unexpected:unexpected.toString(),limit_discarded:limited.toString(),reentrant:reentrant.toString(),active,batches,ring_bytes:allocated,threads,
      accounted:active===0&&published===sent&&admitted===published&&eligible===published+overflow+limited,
      limit_reached:admitted>=BigInt(config.max_events)};
  }
  function stop(reason) {
    if(stopping)return;stopping=true;
    if(stopRecording!==null)stopRecording(budget); // xchg: full fence before inspecting active producers
    if(timer!==null)clearTimeout(timer);if(pump!==null)clearInterval(pump);if(observer!==null)observer.detach();
    for(const entry of states){try{Stalker.unfollow(entry.tid);}catch(e){if(!entry.exited)failures.push('unfollow '+entry.tid+': '+e);}}
    Stalker.flush();const began=Date.now();
    function settle() {
      try {drain();}catch(e){failures.push('drain: '+e);}
      const stats=statistics();
      if(stats.active!==0&&Date.now()-began<1000){setTimeout(settle,5);return;}
      if(stats.active!==0)failures.push('native callbacks remained active at stop');
      Stalker.garbageCollect();
      send({kind:'native_statistics',statistics:stats});
      send({kind:'done',reason:stats.limit_reached?'event_limit':reason,delivered:Number(stats.drained),discarded:(BigInt(stats.overflow)+BigInt(stats.limit_discarded)+BigInt(stats.reentrant)).toString(),followed:states.filter(e=>e.accepted).map(e=>e.tid),failures,native:stats,native_counter_code:resources.code===null?null:resources.code.toString(),
        completeness:'native event admission/transport accounting for declared adopted threads and scope; finite window; native unload/detach still required; kernel execution excluded'});
    }
    setTimeout(settle,5);
  }
  function follow(thread) {
    const tid=thread.id;
    if(stopping||followed.has(tid))return;
    if(tid===agentTid || (thread.name&&/^(gum-|frida-|gmain|gdbus)/.test(thread.name))){if(config.tids.includes(tid))failures.push('requested internal/agent thread excluded: '+tid);return;}
    const bytes=machine.state_size+config.native_capacity*32;
    if(states.length>=256||allocated+bytes>config.native_buffer_bytes){failures.push('native thread/ring budget excluded tid '+tid);return;}
    const memory=Memory.alloc(bytes),ring=memory.add(machine.state_size);
    memory.writeByteArray(new Uint8Array(machine.state_size));
    memory.add(48).writePointer(scopeStart);memory.add(56).writePointer(scopeEnd);memory.add(64).writeU64(config.native_capacity-1);memory.add(72).writePointer(budget);memory.add(80).writePointer(ring);
    const entry={tid,generation:states.length,memory,ring,accepted:false,exited:false};
    states.push(entry);allocated+=bytes;followed.set(tid,entry);
    try {
      Stalker.follow(tid,{events:{exec:config.mode==='exec',block:config.mode==='block',call:config.mode==='call',ret:config.mode==='call',compile:false},onEvent:code,data:memory});
      entry.accepted=true;send({kind:'thread_followed',tid,generation:entry.generation,name:thread.name||null});
    }catch(e){failures.push('follow '+tid+': '+e);}
  }
  recv('stop',()=>stop('host_stop'));
  try {
    if(Process.arch!=='x64'||Process.platform!=='windows'||Frida.version!=='17.9.5')throw new Error('native sink requires pinned Frida 17.9.5 Windows x64 GumEvent ABI');
    if(machine===null||machine.state_size!==112||machine.record_size!==32||machine.budget_size!==24)throw new Error('native sink layout mismatch');
    const capacity=Math.ceil(machine.bytes.length/Process.pageSize)*Process.pageSize;
    code=Memory.alloc(capacity);resources.code=code;
    if(!Memory.protect(code,capacity,'r-x'))throw new Error('native producer protection failed');
    Memory.patchCode(code,machine.bytes.length,writable=>writable.writeByteArray(machine.bytes));
    budget=Memory.alloc(machine.budget_size);resources.budget=budget;budget.writeByteArray(new Uint8Array(machine.budget_size));budget.add(8).writeU64(config.max_events);
    stopRecording=new NativeFunction(code.add(machine.stop_offset),'uint',['pointer'],{scheduling:'exclusive'});
    Stalker.trustThreshold=config.trust_threshold;
    if(config.module!==null){const module=Process.getModuleByName(config.module);scopeStart=module.base;scopeEnd=module.base.add(module.size);send({kind:'scope',module:module.name,base:scopeStart.toString(),size:module.size});}
    const current=Process.enumerateThreads();
    for(const tid of config.tids){const thread=current.find(t=>t.id===tid);if(thread)follow(thread);else failures.push('requested thread missing: '+tid);}
    if(config.follow_new){
      const known=new Set(current.map(t=>t.id));
      observer=Process.attachThreadObserver({onAdded(thread){if(!known.has(thread.id))follow(thread);},onRemoved(thread){known.delete(thread.id);const entry=followed.get(thread.id);if(entry){entry.exited=true;followed.delete(thread.id);send({kind:'thread_removed',tid:thread.id,generation:entry.generation});}}});
    }
    budget.add(16).writeU32(1);
    send({kind:'started',mode:config.mode,transport:'native',followed:states.filter(e=>e.accepted).map(e=>e.tid),follow_new:config.follow_new,failures,ring_capacity:config.native_capacity,ring_byte_budget:config.native_buffer_bytes});
    pump=setInterval(()=>{try{drain();if(u64(budget,0)>=BigInt(config.max_events))stop('event_limit');}catch(e){failures.push(String(e));stop('error');}},2);
    timer=setTimeout(()=>stop('deadline'),config.duration_ms);
  }catch(e){failures.push(String(e));send({kind:'failure',error:String(e)});stop('error');}
}
