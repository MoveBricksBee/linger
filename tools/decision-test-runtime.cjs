'use strict';
const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
function puppeteer(){
 const candidates=[process.env.LINGER_PUPPETEER_PATH,'puppeteer-core','puppeteer',path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core')].filter(Boolean);
 for(const name of candidates){try{return require(name);}catch(error){if(error.code!=='MODULE_NOT_FOUND')throw error;}}
 throw Error('Install puppeteer-core or set LINGER_PUPPETEER_PATH');
}
function browserPath(){
 const candidates=[process.env.CHROME_PATH,process.env.EDGE_PATH,
 ...((process.platform==='win32')?['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe','C:/Program Files/Google/Chrome/Application/chrome.exe','C:/Program Files/Microsoft/Edge/Application/msedge.exe']:process.platform==='darwin'?['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge','/Applications/Chromium.app/Contents/MacOS/Chromium']:['/usr/bin/chromium','/usr/bin/chromium-browser','/usr/bin/google-chrome'])].filter(Boolean);
 const found=candidates.find(p=>fs.existsSync(p));if(found)return found;
 throw Error('No browser found; set CHROME_PATH to the target browser executable');
}
function evidence(browser){return {os:os.platform(),arch:os.arch(),release:os.release(),browser,phoneFixture:'desktop-browser-emulation; physical-device test skipped'};}
module.exports={puppeteer,browserPath,evidence};
