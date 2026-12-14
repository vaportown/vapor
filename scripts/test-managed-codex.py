#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise a bound work-seat launch on an actual PTY with a synthetic Diocles authority."""
import argparse
import json
import os
import pty
import select
import signal
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BRIDGE = (ROOT / 'crates/vapor-providers/src/managed_codex.mjs').read_text()
KEY = '1' * 64
FOREIGN = '2' * 64

FIXTURE = '''
import {existsSync,readFileSync,writeFileSync,unlinkSync} from 'node:fs';
import {join} from 'node:path';
const base=process.argv[2];
const row=id=>({id,email:id+'@example.test'});
export const configPath=()=>existsSync(join(base,'.config/oh/config.json'))?join(base,'.config/oh/config.json'):join(base,'.config/diocles/config.json');
export const loadConfig=async path=>JSON.parse(readFileSync(path));
const flag=name=>existsSync(join(base,name));
export const codexProfileHomes=(_c,id)=>({work:{home:join(base,'codex-profiles',(id==='one'?'1':'2').repeat(64),'home')}});
export const accountAllowedHere=(c,_f,id)=>id==='one'||c.bothHere===true;
export const localCodexCapacity=async c=>({accounts:c.localCodex.profiles.map(p=>({id:p.id,usable:true,quotaLimited:flag('quota'),state:flag('cooldown')?'cooldown':'idle'})),holdBack:c.reserveLastAccount===true&&flag('anotherSpent')});
export const inspectCodexProfileQualification=async({id})=>{
 if(id==='one' && flag('settings-changed')) {
   if(flag('withdraw-before-repair')) {
     const path=configPath();
     const config=JSON.parse(readFileSync(path));
     config.localCodex.profiles=config.localCodex.profiles.filter(seat=>seat.id!==id);
     writeFileSync(path,JSON.stringify(config));
   }
   throw Object.assign(new Error('Work settings changed'),{reason:'profile_provider_unqualified'});
 }
 return {busy:flag('seat-busy'),qualified:!flag('expired'),custody:flag('fenced')||flag('abandoned-passive')?'needs_reconciliation':'available',accountKey:'3'.repeat(64)};
};
export const restoreCodexProfileConfig=flag('legacy-restore')?undefined:async({id})=>{
 if(id!=='one' || process.argv[1]!=='observe') throw new Error('Unexpected settings repair');
 if(flag('repair-busy')) throw Object.assign(new Error('Profile busy'),{reason:'profile_busy'});
 if(flag('repair-fenced')) throw Object.assign(new Error('Profile fenced'),{reason:'profile_quarantined'});
 unlinkSync(join(base,'settings-changed'));
};
export const qualifyCodexProfile=async options=>{
 if(flag('pauseVerify')){
   const client=await options.createClient({});
   writeFileSync(join(base,'verify-started'),'');
   await client.collected;
   writeFileSync(join(base,'verify-finished'),'');
   return {state:'blocked'};
 }
 if(flag('expired'))unlinkSync(join(base,'expired'));return{state:'collected'};
};
let moved=false;
export const resolveCodexProfile=async({config})=>({
  id:'one',version:moved?'0.99.2':'0.99.1',cwd:base,profileKey:'1'.repeat(64),accountKey:'3'.repeat(64),
  executable:join(base,moved?'client-next':'client'),lockDir:base,
  home:config.changedHome?join(base,'changed-home'):base,sqliteHome:join(base,'sqlite'),
});
export const directCodexEnvironment=(p,env)=>({...env,CODEX_HOME:p.home,CODEX_SQLITE_HOME:p.sqliteHome});
export const verifyCodexProfileAuth=async()=>{
 if(flag('removeSeatAtAuth')){const path=configPath();const cfg=JSON.parse(readFileSync(path));cfg.localCodex.profiles=cfg.localCodex.profiles.filter(s=>s.id!=='one');writeFileSync(path,JSON.stringify(cfg));}
 if(flag('enableReserveAtAuth')){const path=configPath();const cfg=JSON.parse(readFileSync(path));cfg.reserveLastAccount=true;writeFileSync(path,JSON.stringify(cfg));}
 return {identityVerified:true,accountKey:'3'.repeat(64),status:{}};
};
// The installed profile manager's reset client rejects model/list.
export const withQualifiedClient=async()=>{throw Error('Unsupported reset-client method.')};
export const readCodexProfileLimits=async(client,account)=>{
 if(account.email!=='one@example.test')throw Error('Unexpected identity');
 const stamp=client.authRevision;
 await client.request('account/read',{refreshToken:false});
 await client.request('account/rateLimits/read');
 await client.request('account/read',{refreshToken:false});
 const observedKey=flag('earlyConflict')?'4'.repeat(64):'3'.repeat(64);
 return {observedKey,status:{accountKey:stamp===client.authRevision?observedKey:null}};
};
export const createCodexClient=async({signal})=>{
 let done;
 const collected=new Promise(resolve=>{done=resolve;});
 return { signal:flag('legacyClose')?new AbortController().signal:signal, collected,
   close:async()=>{done();return {stopped:true,groupGone:true};} };
};
export const withQualifiedUsage=flag('genericOnly')?undefined:async(options,read)=>{
 if(flag('fenced')) return {state:'blocked',reason:'profile_quarantined'};
 if(flag('live')||flag('locked')) return {state:'blocked',reason:'profile_busy',noClientLaunched:!flag('uncertain')};
 if(flag('abandoned-passive')) unlinkSync(join(base,'abandoned-passive'));
 const client=await options.createClient({});
 const lock=join(base,'reader-lock');writeFileSync(lock,'',{flag:'wx'});
 try {
   if(flag('pauseRead')){
     writeFileSync(join(base,'reader-started'),'');
     await Promise.race([client.collected,new Promise(resolve=>{if(client.signal.aborted)resolve();else client.signal.addEventListener('abort',resolve,{once:true});})]);
     return {state:'blocked',reason:'profile_client_unavailable'};
   }
   const first={kind:'primary',usedPercent:12,windowDurationMins:300,resetsAt:2100000000};
   const second={kind:'secondary',usedPercent:34,windowDurationMins:10080,resetsAt:2100000000};
   const windows=flag('weeklyOnly')?[{...second,kind:'primary'}]:[first,second];
   const identity={id:'one',accountKey:'3'.repeat(64),emailMatchesExpected:true};
   const status={windows,accountKey:flag('identityConflict')?'4'.repeat(64):identity.accountKey};
   const result=await read(undefined,identity,status);
   if(options.includeTrailPayer!==true)throw Error('missing opt-in');
   const trailPayer=flag('legacyPayer')?undefined:{accountKey:flag('badPayer')?'wrong':'8'.repeat(64),plan:'plus'};
   return {state:flag('finalChanged')?'blocked':'collected',custodyCollected:!flag('uncollected'),identity,result,trailPayer};
 }finally { await client.close(); unlinkSync(lock); }
};
export const summarizeCodexWindows=()=>({quotaLimited:flag('limited')});
export const modelHold=(_ledger,model)=>flag('heldModel')&&model==='gpt-13-astra'?Date.now()+5000:null;
export const readJSON=async()=>null;
export const applyCodexQuota=()=>true;
export const writePrivate=async()=>{if (flag('watchQuotaWrite'))writeFileSync(join(base,'quota-written'),'');};
export const managedSessions=async(profile)=>{
 if(!profile?.id||!profile?.profileKey||!profile?.lockDir)throw Error('invalid managedSessions profile');
 return {live:flag('live')?[{state:'live'}]:[],open:flag('fenced')||flag('open')?[null]:[]};
};
export const inspectCodexProfile=async(options)=>{
 if(process.argv[1]==='observe')writeFileSync(join(base,'inspected'),'');
 if(process.argv[1]==='models'){
   if(flag('lostAuthority'))return {state:'blocked'};
   // Only the manager holding its runtime lock can move an idle profile to a new build.
   moved=flag('moveBuild')||flag('retargetAfterRead');
   const profile=await resolveCodexProfile(options);
   const intent=join(base,'catalog-launching');
   writeFileSync(intent,'',{flag:'wx'});
   const client=await options.createClient({
     executable:profile.executable,cwd:profile.cwd,env:directCodexEnvironment(profile,process.env),profileContext:true,
     onStarted:async({pid,pgid})=>{
       if(pid<=1||pid!==pgid)throw Error('invalid group');
       writeFileSync(join(base,'catalog-pid'),String(pid));
       unlinkSync(intent);
     },
   });
   try{
     if(client.clientVersion!==profile.version||client.codexHome!==profile.home)throw Error('wrong client');
     const login=await client.request('account/read',{refreshToken:false});
     if(login.account.email!=='one@example.test')throw Error('wrong sign-in');
     await client.request('account/rateLimits/read',{});
     await client.request('account/read',{refreshToken:false});
   }finally{
     const collected=await client.close();
     if(!collected.stopped||!collected.groupGone)throw Error('client not collected');
   }
   if(flag('retargetAfterRead'))moved=false;
 }else{
   const client=await options.createClient({});
   await client.close();
 }
 const key=flag('identityConflict')?'4'.repeat(64):'3'.repeat(64);
 return {state:flag('finalChanged')?'blocked':'collected',custodyCollected:!flag('uncollected'),
   identity:{id:options.id,accountKey:key,emailMatchesExpected:true},
   status:{accountKey:key,windows:[{kind:'primary',usedPercent:19,windowDurationMins:300,resetsAt:2100000000}]}};
};
export const managedProfileLock=async(_p,fn)=>{
 if (flag('retargetWhileWaiting')) {const file=configPath(),cfg=JSON.parse(readFileSync(file));cfg.changedHome=true;writeFileSync(file,JSON.stringify(cfg));}
 return await fn();
};
export const openManagedSession=async(_p,r)=>{writeFileSync(join(base,'record'),JSON.stringify(r));return r;};
export const markManagedSession=async(_p,r,patch)=>{
 const n={...r,...patch};writeFileSync(join(base,'record'),JSON.stringify(n));
 if (flag('switchAuthorityAtMark')) unlinkSync(configPath());
 if (flag('rewriteBindingAtMark')) {const file=configPath(),cfg=JSON.parse(readFileSync(file));cfg.changedHome=true;writeFileSync(file,JSON.stringify(cfg));}
 return n;
};
export const closeManagedSession=async()=>{unlinkSync(join(base,'record'));};
'''


def setup(home):
    source = home / 'owner/runner/src'
    source.mkdir(parents=True)
    (source/'fixture.mjs').write_text(FIXTURE)
    for name in ['config','codex-profiles','account-policy','local-codex-capacity','managed-sessions','files','resets']:
        (source / f'{name}.mjs').write_text("export * from './fixture.mjs';\n")
    owner = source.parent / 'bin/diocles'; owner.parent.mkdir(); owner.write_text('fixture'); owner.chmod(0o700)
    alias = home / '.local/bin/diocles'; alias.parent.mkdir(parents=True); alias.symlink_to(owner)
    config = home / '.config/diocles/config.json'; config.parent.mkdir(parents=True)
    config.write_text(json.dumps({'device':{'id':'local'}, 'localCodex':{'enabled':True,'authorityDeviceId':'local','profiles':[{'id':i,'email':f'{i}@example.test'} for i in ['one','two']]}}))
    client=home/'client';client.write_text('''#!/usr/bin/env python3
import json,os,sys
from pathlib import Path
h=Path(os.environ['CODEX_HOME'])
if 'app-server' in sys.argv:
    assert 'forced_login_method="chatgpt"' in sys.argv
    count=0;listed=False;finalRead=False
    for line in sys.stdin:
        assert int((h/'catalog-pid').read_text())==os.getpid()==os.getpgrp()
        m=json.loads(line); method=m['method']; params=m.get('params',{})
        if method=='initialize':
            version='0.99.2' if sys.argv[0].endswith('client-next') else '0.99.1'
            value={'userAgent':'vapor/'+version+' (test)','codexHome':str(h)}
        elif method=='initialized':continue
        elif method=='account/read':
            count+=1
            assert params=={'refreshToken':False}
            email='other@example.test' if (h/'switchLogin').exists() and count>1 else 'one@example.test'
            value={'account':{'type':'chatgpt','email':email},'requiresOpenaiAuth':True}
            if (h/'changeWorkspace').exists() and finalRead:value['account']['workspaceId']='different'
        elif method=='account/rateLimits/read':finalRead=listed;value={}
        elif method=='model/list':
            listed=True
            if (h/'earlyConflict').exists():(h/'listedAfterMismatch').touch()
            assert params['includeHidden']==False and params['limit']==100
            second=params['cursor']=='second'
            if second and (h/'changeSeatDuringModels').exists():
                current=h/'.config/oh/config.json'
                config=json.loads(current.read_text());config['changedHome']=True;current.write_text(json.dumps(config))
            if (h/'changeRevision').exists():print(json.dumps({'method':'account/updated'}),flush=True)
            if (h/'malformed').exists():print('malformed',flush=True);continue
            if (h/'oversized').exists():print('a'*4_300_000,flush=True);continue
            if (h/'serverRequest').exists():print(json.dumps({'id':m['id'],'method':'approval/request'}),flush=True);continue
            def model(n):return {'model':f'gpt-{n}-astra','supportedReasoningEfforts':[{'reasoningEffort':'ultra'}]}
            value={'data':[model(13)] if second else [model(12),dict(model(99),hidden=True)],'nextCursor':None if second and not (h/'endless').exists() else 'second'}
            if (h/'badHidden').exists():
                value['data'].append(dict(model(100),hidden='true'))
                value['data'].append(dict(model(101),model=None,id='gpt-101-astra'))
                value['data'].append(dict(model(102),hidden=None))
        else:raise AssertionError(method)
        reply=json.dumps({'id':m['id'],'result':value})
        if method=='account/read' and ((count==1 and (h/'lateStartup').exists()) or (finalRead and (h/'trailingUpdate').exists())):
            reply+='\\n'+json.dumps({'method':'account/updated'})
        print(reply,flush=True)
    sys.exit(0)
(h/'native-ran').touch();r=json.loads((h/'record').read_text());assert os.tcgetpgrp(0)==os.getpgrp()==os.getpid()==r['pid']==r['pgid'];assert os.environ['CODEX_SQLITE_HOME']==str(h/'sqlite');assert 'forced_login_method="chatgpt"' in sys.argv;(h/'native-argv.json').write_text(json.dumps(sys.argv[1:]));print('BOUND-PTY-OK');
''');client.chmod(0o700)
    shutil.copy2(client,home/'client-next')


def run_on_pty(argv, env=None):
    pid, master = pty.fork()
    if pid == 0:
        os.execve(argv[0], argv, env if env is not None else os.environ)
    output = bytearray()
    deadline = time.monotonic() + 15
    try:
        while time.monotonic() < deadline:
            if not select.select([master], [], [], max(0, deadline - time.monotonic()))[0]:
                break
            try:
                data = os.read(master, 8192)
            except OSError:
                break
            if not data:
                break
            output.extend(data)
    finally:
        os.close(master)
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            found, status = os.waitpid(pid, os.WNOHANG)
            if found:
                break
            time.sleep(.05)
        else:
            os.kill(pid, signal.SIGKILL)
            _, status = os.waitpid(pid, 0)
    return os.waitstatus_to_exitcode(status), bytes(output)


def main(binary):
    with tempfile.TemporaryDirectory() as temp:
        home=Path(temp);setup(home)
        node=shutil.which('node'); assert node, 'Node is required for the synthetic Diocles authority'
        def command(mode,*args):return [node,'--input-type=module','-e',BRIDGE,'--',mode,str(home),*map(str,args)]
        def read(mode,*args):return json.loads(subprocess.check_output(command(mode,*args),timeout=5))
        legacy=home/'.config/diocles/config.json'; canonical=home/'.config/oh/config.json'
        assert read('inventory')[0]['ready']  # The old-only installation still works.
        canonical.parent.mkdir(); canonical.write_bytes(legacy.read_bytes()); legacy.unlink()
        assert read('inventory')[0]['ready']  # Current-only installation.
        legacy.write_text(json.dumps({'localCodex':{'enabled':False}}))
        roster=read('inventory');assert [(s['ready'],s['reason']) for s in roster]==[(True,'ready'),(False,'other_machine')]
        assert roster[1]['identity'] is None  # The manager never opens a profile assigned elsewhere.
        # An unreconciled managed session record must fence inventory and qualify before launch.
        (home/'open').touch()
        fenced=read('inventory')[0]
        assert not fenced['ready'] and fenced['reason']=='needs_reconciliation', fenced
        fenced_qualify=read('qualify',KEY)
        assert not fenced_qualify['ready'] and fenced_qualify['reason']=='needs_reconciliation', fenced_qualify
        (home/'open').unlink()
        (home/'expired').touch(); assert read('qualify',FOREIGN)['reason']=='other_machine' and (home/'expired').exists(); assert read('qualify',KEY)['ready']
        catalog=read('models',KEY)
        assert len(catalog['identity'])==64 and [row['model'] for row in catalog['models']]==['gpt-12-astra','gpt-13-astra']
        for flag in [
            'live', 'lateStartup', 'trailingUpdate', 'moveBuild', 'retargetAfterRead',
            'uncollected', 'identityConflict', 'earlyConflict', 'finalChanged', 'malformed', 'oversized', 'serverRequest',
            'switchLogin', 'changeWorkspace', 'changeRevision', 'endless', 'limited', 'open', 'badHidden', 'heldModel',
        ]:
            (home/flag).touch()
            check=subprocess.run(command('models',KEY),capture_output=True,timeout=5)
            assert not (home/'catalog-launching').exists(),flag
            assert not (home/'listedAfterMismatch').exists(),flag
            if flag in ['live','badHidden','lateStartup']:
                assert check.returncode==0 and json.loads(check.stdout)==catalog
            elif flag=='moveBuild':
                settled=json.loads(check.stdout)
                assert settled['models']==catalog['models'] and settled['identity']!=catalog['identity']
            elif flag=='heldModel':
                assert check.returncode==0 and json.loads(check.stdout)['models']==catalog['models'][:1]
            else:
                assert check.returncode and not check.stdout,flag
            (home/flag).unlink()
        original=canonical.read_text()
        (home/'changeSeatDuringModels').touch()
        interrupted=subprocess.run(command('models',KEY),capture_output=True,timeout=5)
        assert interrupted.returncode and not interrupted.stdout, 'Published a catalog after the seat changed'
        (home/'changeSeatDuringModels').unlink()
        canonical.write_text(original)
        moved=json.loads(original); moved['changedHome']=True; canonical.write_text(json.dumps(moved))
        stale=subprocess.run(command('launch',KEY,binary,'--model','gpt-13-astra'),env={**os.environ,'VAPOR_MANAGED_CODEX_MODEL_BINDING':catalog['identity']},capture_output=True,timeout=5)
        assert stale.returncode and not (home/'record').exists() and b'unavailable' in stale.stderr
        canonical.write_text(original)
        assert read('models',KEY)['identity']==catalog['identity']
        assert subprocess.run(command('models',FOREIGN),capture_output=True,timeout=5).returncode
        (home/'lostAuthority').touch()
        assert subprocess.run(command('models',KEY),capture_output=True,timeout=5).returncode
        (home/'lostAuthority').unlink()
        changed=subprocess.run(command('launch',KEY,binary,'--model','gpt-13-astra'),env={**os.environ,'VAPOR_MANAGED_CODEX_MODEL_BINDING':'4'*64},capture_output=True,timeout=5)
        assert changed.returncode and not (home/'record').exists()
        (home/'pauseVerify').touch(); (home/'expired').touch()
        with subprocess.Popen(command('qualify',KEY,'--watch-parent'),stdin=subprocess.PIPE,stdout=subprocess.PIPE) as verifier:
            deadline=time.monotonic()+3
            while not (home/'verify-started').exists() and time.monotonic()<deadline and verifier.poll() is None:
                time.sleep(.01)
            assert (home/'verify-started').exists()
            verifier.stdin.close()
            assert verifier.wait(timeout=5) in (0,1) and (home/'verify-finished').exists()
        assert (home/'expired').exists()
        (home/'pauseVerify').unlink(); assert read('qualify',KEY)['ready']
        obs=read('observe',KEY); assert obs['usage']['five_hour']['used']==1200 and obs['usage']['weekly']['window_secs']==604800
        assert obs['payer_key']=='8'*64 and obs['plan']=='plus'
        # A read reserved for idle profiles can decline before starting a client.
        # A live, qualified managed session permits a separate read-only inspection.
        (home/'locked').touch()
        idle_locked=read('observe',KEY)
        assert idle_locked['reason']!='ready' and not (home/'inspected').exists()
        (home/'locked').unlink()
        (home/'live').touch()
        assert read('inventory')[0]['ready']
        active=read('observe',KEY)
        assert active['reason']=='ready' and active['usage']['five_hour']['used']==1900, active
        assert active['payer_key'] is None and active['plan'] is None
        for flag in ['open','uncertain','fenced','uncollected','identityConflict','finalChanged','limited']:
            (home/'inspected').unlink(missing_ok=True)
            (home/flag).touch()
            attempt=subprocess.run(command('observe',KEY),capture_output=True,timeout=5)
            assert attempt.returncode or json.loads(attempt.stdout)['reason']!='ready',flag
            if flag in ['open','uncertain','fenced']:
                assert not (home/'inspected').exists(),flag
            (home/flag).unlink()
        (home/'live').unlink()
        settings_changed = home / 'settings-changed'
        settings_changed.touch()
        assert read('inventory')[0]['reason']=='unavailable' and settings_changed.exists()
        assert read('observe',FOREIGN)['reason']=='other_machine' and settings_changed.exists()
        for flag, reason in (
            ('legacy-restore', 'unavailable'),
            ('repair-busy', 'busy'),
            ('repair-fenced', 'needs_reconciliation'),
        ):
            (home / flag).touch()
            blocked = read('observe', KEY)
            assert blocked['reason'] == reason and blocked['usage'] is None
            assert settings_changed.exists()
            (home / flag).unlink()
        repaired = read('observe', KEY)
        assert repaired['usage']['weekly']['used'] == 3400 and repaired['payer_key'] == obs['payer_key']
        assert not settings_changed.exists()

        # spec[verify harness.identity.not-fungible]
        settings_changed.touch()
        withdrawal = home / 'withdraw-before-repair'
        withdrawal.touch()
        assert read('observe', KEY)['usage'] is None and settings_changed.exists()
        settings_changed.unlink()
        withdrawal.unlink()
        canonical.write_text(original)

        for flag in ['legacyPayer','badPayer']:
            (home/flag).touch(); older=read('observe',KEY)
            assert older['usage'] and older['payer_key'] is None and older['plan'] is None
            (home/flag).unlink()
        (home/'weeklyOnly').touch(); weekly=read('observe',KEY)['usage']; assert weekly['five_hour'] is None and weekly['weekly']['used']==3400; (home/'weeklyOnly').unlink()
        for flag in ['identityConflict','finalChanged','uncollected','fenced','genericOnly']:
            (home/flag).touch()
            rejected=subprocess.run(command('observe',KEY),capture_output=True,timeout=5)
            assert rejected.returncode or json.loads(rejected.stdout)['usage'] is None
            (home/flag).unlink()
        assert not (home/'unsafe-generic').exists(), 'Passive usage attempted a generic provider operation'
        (home/'abandoned-passive').touch(); assert read('observe',KEY)['usage'] and not (home/'abandoned-passive').exists()
        (home/'pauseRead').touch()
        for legacy_close in [False, True]:
            if legacy_close: (home/'legacyClose').touch()
            with subprocess.Popen(command('observe',KEY,'--watch-parent'),stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as reader:
                deadline=time.monotonic()+4
                while not (home/'reader-started').exists() and reader.poll() is None and time.monotonic()<deadline: time.sleep(.01)
                assert (home/'reader-started').exists()
                reader.stdin.close()
                assert reader.wait(timeout=5) in [0,1]
                assert not (home/'reader-lock').exists()
            (home/'reader-started').unlink()
        (home/'pauseRead').unlink()
        assert read('observe',KEY)['usage']
        bad=subprocess.run(command('launch',KEY,binary,'--config','model_provider="other"'),capture_output=True,timeout=5);assert bad.returncode and not (home/'record').exists()
        (home/'limited').touch(); denied=subprocess.run(command('launch',KEY,binary),capture_output=True,timeout=5);assert denied.returncode and not (home/'record').exists();(home/'limited').unlink()
        config_path=canonical
        initial=config_path.read_text()
        (home/'watchQuotaWrite').touch(); (home/'retargetWhileWaiting').touch()
        stale=subprocess.run(command('observe',KEY),capture_output=True,timeout=5)
        assert stale.returncode and not stale.stdout and not (home/'quota-written').exists()
        (home/'watchQuotaWrite').unlink(); (home/'retargetWhileWaiting').unlink(); canonical.write_text(initial)
        legacy.write_text(initial)  # The fallback would also authorize this seat.
        for change in ['switchAuthorityAtMark', 'rewriteBindingAtMark', 'retargetWhileWaiting']:
            (home/change).touch()
            status, output = run_on_pty(command('launch',KEY,binary))
            assert status != 0 and b'unavailable' in output
            assert not (home/'record').exists() and not (home/'native-ran').exists()
            assert not (home/'changed-home/native-ran').exists()
            (home/change).unlink(); canonical.write_text(initial)
        (home/'removeSeatAtAuth').touch(); withdrawn=subprocess.run(command('launch',KEY,binary),capture_output=True,timeout=5)
        assert withdrawn.returncode and not (home/'record').exists(); (home/'removeSeatAtAuth').unlink(); config_path.write_text(initial)
        config=json.loads(initial); config['bothHere']=True; config_path.write_text(json.dumps(config))
        (home/'enableReserveAtAuth').touch(); (home/'anotherSpent').touch()
        refused=subprocess.run(command('launch',KEY,binary),capture_output=True,timeout=5)
        assert refused.returncode and b'reserve_held' in refused.stderr and not (home/'record').exists()
        assert all(s['reason']=='reserve_held' for s in read('inventory')) and read('observe',KEY)['reason']=='reserve_held'
        (home/'anotherSpent').unlink(); (home/'enableReserveAtAuth').unlink()
        # A folder issue cannot hide a restriction that also applies to the native alias.
        for flag, reason in [('anotherSpent','reserve_held'), ('quota','quota_limited'),
                             ('cooldown','quota_limited'), ('seat-busy','busy')]:
            (home/flag).touch()
            for fault in ['open', 'fenced', 'expired']:
                (home/fault).touch()
                blocked=read('inventory')[0]
                assert not blocked['ready'] and blocked['reason']==reason, (flag, fault, blocked)
                if fault=='fenced':
                    # An unsuccessful passive read must also keep the restriction.
                    assert read('observe',KEY)['reason']==reason, (flag, fault)
                (home/fault).unlink()
            (home/flag).unlink()
        assert all(s['ready'] for s in read('inventory'))  # Both seats have room with reserve enabled.
        status, output = run_on_pty(command('launch',KEY,binary,'--model','fixture'),
                                    {**os.environ, 'VAPOR_MANAGED_CODEX_MODEL_BINDING':read('models',KEY)['identity']})
        assert status == 0 and b'BOUND-PTY-OK' in output, output[-900:]
        assert not (home/'record').exists()
        native_args = home / 'native-argv.json'
        default_args = json.loads(native_args.read_text())
        assert not any('approvals_reviewer' in arg for arg in default_args)
        reviewed = ['--sandbox', 'workspace-write', '--ask-for-approval', 'on-request',
                    '-c', 'approvals_reviewer="auto_review"']
        status, output = run_on_pty(command('launch', KEY, binary, *reviewed))
        assert status == 0 and b'BOUND-PTY-OK' in output, output[-900:]
        assert json.loads(native_args.read_text())[-len(reviewed):] == reviewed
        assert not (home / 'record').exists()
        # Both native spellings have the same bounded meaning. Normalize here
        # so an older managed client does not have to know the new switch.
        for flag in ['--approve-for-me', '--not-so-yolo']:
            prompt = ['--', '--approve-for-me']
            status, output = run_on_pty(command('launch', KEY, binary, flag, *prompt))
            assert status == 0 and b'BOUND-PTY-OK' in output, (flag, output[-900:])
            assert json.loads(native_args.read_text())[-len(reviewed + prompt):] == reviewed + prompt
            assert not (home / 'record').exists()
        # Long options can carry their values after the first equals sign.
        # Match the split form even for clients that only support separate values.
        for options, forwarded in [
            (['--sandbox=read-only'], ['--sandbox', 'read-only']),
            (['--model=gpt-13-astra', '--ask-for-approval=untrusted'],
             ['--model', 'gpt-13-astra', '--ask-for-approval', 'untrusted']),
            (['--sandbox=workspace-write', '--ask-for-approval=on-request',
              '--config=approvals_reviewer="auto_review"'], reviewed[:4] + ['--config', reviewed[5]]),
        ]:
            prompt = ['--', '--sandbox=workspace-write']
            status, output = run_on_pty(command('launch', KEY, binary, *options, *prompt))
            assert status == 0 and b'BOUND-PTY-OK' in output, (options, output[-900:])
            assert json.loads(native_args.read_text())[-len(forwarded + prompt):] == forwarded + prompt
            assert not (home / 'record').exists()
        # Flags in the prompt do not establish the selected sandbox or approval policy.
        for options in [
            reviewed[:2] + reviewed[4:], reviewed[2:], reviewed[4:] + ['--'] + reviewed[:4],
            reviewed + ['-a', 'untrusted'], reviewed + ['-s', 'read-only'],
            reviewed + ['--full-auto'], ['--dangerously-bypass-approvals-and-sandbox'] + reviewed,
            reviewed[:4] + ['-c', 'approvals_reviewer=unknown'],
            ['--approve-for-me', '--not-so-yolo'], ['--not-so-yolo', '-s', 'read-only'],
            ['-a', 'never', '--approve-for-me'], ['--approve-for-me', '--full-auto'],
            ['--approve-for-me', '--dangerously-bypass-approvals-and-sandbox'],
            ['--approve-for-me'] + reviewed[4:], reviewed[:2] + ['--approve-for-me'],
            reviewed + reviewed[4:], reviewed + reviewed[:2], reviewed + reviewed[2:4],
            ['--model='], ['--sandbox=--search'], ['--config=model_provider="other"'],
            ['--search=yes'], ['--approve-for-me=1'], ['--=prompt'], ['--unknown=read-only'],
            ['--sandbox=read-only', '--approve-for-me'], reviewed + ['--ask-for-approval=never'],
            ['--ask-for-approval=on-request', '--config=approvals_reviewer=auto_review'],
            ['--approve-for-me', '--config=approvals_reviewer=auto_review'],
            ['--model', 'fixture', '--model=gpt-13-astra'],
        ]:
            native_args.unlink(missing_ok=True)
            refused = subprocess.run(command('launch', KEY, binary, *options), capture_output=True, timeout=5)
            assert refused.returncode and b'unavailable' in refused.stderr
            assert not native_args.exists() and not (home / 'record').exists()
        aliases = ['-a', 'on-request', '-s', 'workspace-write', '--config', 'approvals_reviewer=auto_review']
        status, output = run_on_pty(command('launch', KEY, binary, *aliases, '--', 'fixture prompt'))
        assert status == 0 and b'BOUND-PTY-OK' in output, output[-900:]
        assert json.loads(native_args.read_text())[-len(aliases)-2:] == aliases + ['--', 'fixture prompt']
        print('Managed work seat identity, assignment, denied override, quota, PTY foreground group and custody cleanup passed.')

if __name__=='__main__':
    parser=argparse.ArgumentParser(); parser.add_argument('--vapor',type=Path,default=ROOT/'target/debug/vapor'); main(parser.parse_args().vapor.resolve())
