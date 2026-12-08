'use strict';
const fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto'),os=require('node:os'),{execFileSync}=require('node:child_process');
const option=name=>{const at=process.argv.indexOf(name);return at<0?null:process.argv[at+1];};
const hash=bytes=>crypto.createHash('sha256').update(bytes).digest('hex');
const inputs=['src-tauri/src','src-tauri/resources','frontend','.linger-reference','src-tauri/Cargo.toml','src-tauri/Cargo.lock','src-tauri/tauri.conf.json','src-tauri/build.rs'];
const files=[...new Set(execFileSync('git',['ls-files','-z','--cached','--others','--exclude-standard','--',...inputs],{encoding:'utf8'}).split('\0').filter(file=>file&&fs.existsSync(file)))].sort();
const source=Object.fromEntries(files.map(file=>[file,hash(fs.readFileSync(file))]));
const digest=hash(JSON.stringify(source)),freeze=path.resolve(option('--freeze')||'.linger-recon/universal-decisions/source-snapshot.json');
if(!option('--binary')){fs.mkdirSync(path.dirname(freeze),{recursive:true});fs.writeFileSync(freeze,JSON.stringify({schemaVersion:1,recordedAt:new Date().toISOString(),digest,files:source},null,2));console.log(JSON.stringify({freeze,digest,fileCount:files.length}));}
else{
 const before=JSON.parse(fs.readFileSync(freeze,'utf8'));if(before.digest!==digest)throw Error('Build inputs changed after freeze; rebuild and repeat affected checks');
 const binary=path.resolve(option('--binary')),report=option('--checks')?JSON.parse(fs.readFileSync(option('--checks'),'utf8')):null;
 if(!report?.passed)throw Error('Passing checks report required');
 const bytes=fs.readFileSync(binary);let target=option('--target');
 if(report.binarySha256!==hash(bytes))throw Error('Checks report belongs to a different binary');
 if(!target&&bytes.subarray(0,2).toString()==='MZ'){const machine=bytes.readUInt16LE(bytes.readUInt32LE(0x3c)+4);target=machine===0x8664?'x86_64-pc-windows-msvc':machine===0xaa64?'aarch64-pc-windows-msvc':null;}
 if(!target&&bytes.readUInt32LE(0)===0xfeedfacf){const cpu=bytes.readUInt32LE(4);target=cpu===0x0100000c?'aarch64-apple-darwin':cpu===0x01000007?'x86_64-apple-darwin':null;}
 if(!target)throw Error('Unknown artifact target; pass --target from the actual build');
 const candidates=[{target,path:binary,sha256:hash(bytes),status:'private-fixtures-passed; production not replaced'},...['x86_64-pc-windows-msvc','aarch64-apple-darwin','x86_64-apple-darwin'].filter(t=>t!==target).map(target=>({target,status:'not built/certified in this environment'}))];
 const manifest={schemaVersion:1,recordedAt:new Date().toISOString(),sourceDigest:digest,sourceSnapshot:freeze,host:{os:os.platform(),arch:os.arch()},candidates,checks:path.resolve(option('--checks')),hardwareTests:report.skipped,notUniversalNativeCoverage:true};
 const out=path.join(path.dirname(freeze),'artifact-manifest.json');fs.writeFileSync(out,JSON.stringify(manifest,null,2));console.log(JSON.stringify({manifest:out,sha256:manifest.candidates[0].sha256}));
}
