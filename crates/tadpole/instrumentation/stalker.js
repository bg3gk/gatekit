// Runs in independent Gum runtime. Native producers account every accepted callback.
(function(config) {
  'use strict';
  if(config.mode==='coverage') nativeCoverage(config);
  else nativeTrace(config,TADPOLE_NATIVE_CONFIG);
})(TADPOLE_CONFIG);

// Native AMD64 entry counters: no per-hit JavaScript, and no return hooks retained across waits.
function nativeCoverage(config) {
  const stride=32, counters=Memory.alloc(config.functions.length*8);
  counters.writeByteArray(new Uint8Array(config.functions.length*8));
  const capacity=Math.ceil(config.functions.length*stride/Process.pageSize)*Process.pageSize;
  const code=Memory.alloc(capacity), image=new Uint8Array(capacity); image.fill(0xcc);
  const listeners=[], accepted=[], failures=[];
  const resources={code,counters};
  globalThis.__tadpoleCoverageResources=resources;
  let stopped=false, timer=null, hotTimer=null;
  for(let i=0;i<config.functions.length;i++) {
    const offset=i*stride, counter=BigInt(counters.add(i*8).toString());
    const bytes=[0x50,0x48,0xb8]; // push rax; mov rax, imm64
    for(let n=0;n<8;n++) bytes.push(Number((counter>>BigInt(n*8))&255n));
    bytes.push(0xf0,0x48,0xff,0x00,0x58,0xc3); // lock inc qword [rax]; pop rax; ret
    image.set(bytes,offset);
  }
  code.writeByteArray(image);
  if(!Memory.protect(code,capacity,'r-x')) throw new Error('native counter code protection failed');
  function stop(reason) {
    if(stopped)return;stopped=true;if(timer!==null)clearTimeout(timer);if(hotTimer!==null)clearInterval(hotTimer);
    for(const listener of listeners){try{listener.detach();}catch(e){failures.push(String(e));}}
    Interceptor.flush();
    const counts=accepted.map(entry=>({address:entry.address,count:counters.add(entry.index*8).readU64().toString(),hot_disabled:entry.hot}));
    send({kind:'native_counts',counts});
    setTimeout(()=>send({kind:'done',reason,delivered:counts.reduce((sum,c)=>sum+BigInt(c.count),0n).toString(),discarded:0,followed:[],functions:accepted.length,native_counter_code:resources.code.toString(),failures,completeness:'entry counters over explicitly accepted function hooks; setup/teardown are not globally atomic'}),50);
  }
  recv('stop',()=>stop('host_stop'));
  try {
    let target=null;if(config.module!==null)target=Process.getModuleByName(config.module);
    const unique=new Set();
    for(let i=0;i<config.functions.length;i++) {
      const address=ptr(config.functions[i]);const key=address.toString();if(unique.has(key))continue;unique.add(key);
      if(target!==null&&(address.compare(target.base)<0||address.compare(target.base.add(target.size))>=0)){failures.push('outside module: '+key);continue;}
      try{const listener=Interceptor.attach(address,{onEnter:code.add(i*stride)});listeners.push(listener);accepted.push({address:key,index:i,listener,hot:false});}
      catch(e){failures.push(key+': '+e);}
    }
    Interceptor.flush();
    for(const entry of accepted)counters.add(entry.index*8).writeU64(0);
    send({kind:'started',mode:'coverage',accepted:accepted.map(e=>e.address),failures});
    if(config.hot_limit>0)hotTimer=setInterval(()=>{let changed=false;for(const entry of accepted){if(!entry.hot&&BigInt(counters.add(entry.index*8).readU64().toString())>BigInt(config.hot_limit)){entry.listener.detach();entry.hot=true;changed=true;}}if(changed)Interceptor.flush();},250);
    timer=setTimeout(()=>stop('deadline'),config.duration_ms);
  }catch(e){failures.push(String(e));send({kind:'failure',error:String(e)});stop('error');}
}
