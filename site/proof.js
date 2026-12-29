/* 首頁「最後一校」的互動，只有 index.html 使用。外觀設定由 theme.js 管（window.__shanjieTheme）。
   每一版的成績讀 /data/bench.json；記憶體只寫在 MEMORY，頁面上其他地方都由它算出來，
   tools/check_doc_facts.py 會拿它和 how.html 的表比對。 */
(function(){
"use strict";
/* 平台、版本、日期、量的名稱；a 記憶體優先、b 速度優先，各是 [打字中, 打字中第二種量, 停手後, 停手後第二種量]，每格是各趟的數字 */
var MEMORY=[
{"n":"macOS","v":"v1.4.0","d":"2026-12-28","u":"RSS","u2":"phys_footprint","a":[["91.8","87.5","92.4"],["28.1","31.4","25.0"],["79.2","75.1","79.8"],["15.1","18.9","12.2"]],"b":[["356.3","357.4"],["20.6","19.3"],["252.7","254.0"],["17.8","16.5"]]},
{"n":"Windows","v":"v1.4.0","d":"2026-12-28","u":"工作集","u2":"私有","a":[["20.2","20.2"],["23.1","23.2"],["1.0","0.3"],["12.2","12.0"]],"b":[["71.5","71.2"],["13.9","14.1"],["0.7","1.4"],["12.8","11.9"]]},
{"n":"Linux","v":"v1.4.0","d":"2026-12-28","u":"RSS","u2":null,"a":[["28.9","28.9"],null,["17.7","17.6"],null],"b":null}
];
var PKV="v1.4.0"; /* Project Key 5,700 句目前量過的善解版本，數字同 site/how.html#long-run */
/* [每鍵 ms, 語意重排每句 p50 ms]；a 記憶體優先、b 速度優先。取自 site/how.html#speed 與 /data/bench.json（各平台量法與硬體不同，見 LATENCY_NOTE，不可跨平台互比） */
var LATENCY={"macOSa":[0.62,10.6],"macOSb":[0.32,null],"Windowsa":[1.26,null],"Windowsb":[null,null],"Linuxa":[1.55,15.2]};
var LATENCY_NOTE={"macOS":["p95，M6 引擎","p50，M6 重排"],"Windows":["p50，VM 計時版含組字",null],"Linux":["p50，VM 引擎來回","p50，VM 引擎重排"]};
var LATENCY_TAG={"macOS":["p95","p50"],"Windows":["p50",null],"Linux":["p50","p50"]};
function both(r){return r.join("／")}
var MISSING="現在讀不到各版數字，完整紀錄在基準測試頁。";
/* 沒量或量失敗的格是 null。每版最後一次量測：[版本, 聊天 RSS, 開發集聊天, 開發集書面, 回報聊天, 回報書面, 書面 RSS]，答對句數 */
var BENCH=fetch("/data/bench.json").then(function(r){if(!r.ok)throw new Error(r.status);return r.json()}).then(function(d){var last={};d.suite_v2.forEach(function(r){last[r.version]=r});if(!d.suite_v2.length)throw new Error("empty");
  return Object.keys(last).sort(function(a,b){return a.localeCompare(b,"en",{numeric:true})}).map(function(v){var r=last[v],t=function(k){var a=r.accuracy&&r.accuracy[k];return a&&typeof a.top1==="number"?a.top1:null},c=r.speed||{},mb=function(x){return x&&x.rss_mb!=null?Math.round(x.rss_mb*10)/10:null};return[v,mb(c),t("dev302/chat"),t("dev302/formal"),t("user-reported/chat"),t("user-reported/formal"),mb(c.formal)]})});

(function(){
var want="system",still=window.matchMedia&&window.matchMedia("(prefers-reduced-motion:reduce)").matches;
var $=function(i){return document.getElementById(i)},NS="http://www.w3.org/2000/svg";
function el(t,c,x){var e=document.createElement(t);if(c)e.className=c;if(x!=null)e.textContent=x;return e}
function sv(t,a,x){var e=document.createElementNS(NS,t);for(var k in a)e.setAttribute(k,a[k]);if(x!=null)e.textContent=x;return e}
function clear(n){while(n.firstChild)n.removeChild(n.firstChild)}
function press(g,on){g.querySelectorAll("button").forEach(function(b){b.setAttribute("aria-pressed",String(on(b)))})}
var pc=function(a,n){return(Math.round(a/n*1000+1e-9)/10).toFixed(1)+"%"};
/* 外觀 */
var T=window.__shanjieTheme,tb=document.querySelectorAll("[data-set]");
function mark(){var c=T.get();tb.forEach(function(b){b.setAttribute("aria-pressed",String(b.getAttribute("data-set")===c))})}
tb.forEach(function(b){b.addEventListener("click",function(){want=b.getAttribute("data-set");var ap=function(){T.set(want);mark()};
  if(document.startViewTransition&&!still){var vt=document.startViewTransition(ap),no=function(){};vt.ready.catch(no);vt.finished.catch(no);vt.updateCallbackDone.catch(no);setTimeout(ap,400)}else ap()})});mark();
/* 平台頁籤與複製 */
var tabs=Array.from(document.querySelectorAll("[role=tab]"));
function tab(i,f){tabs.forEach(function(t,k){var on=k===i;t.setAttribute("aria-selected",String(on));t.tabIndex=on?0:-1;$(t.getAttribute("aria-controls")).hidden=!on});if(f)tabs[i].focus()}
tabs.forEach(function(t,i){t.addEventListener("click",function(){tab(i)});t.addEventListener("keydown",function(e){if(e.key==="ArrowRight")tab((i+1)%3,true);if(e.key==="ArrowLeft")tab((i+2)%3,true)})});
var ua=navigator.userAgent||"",os=/Windows/.test(ua)?1:/Linux|X11/.test(ua)&&!/Android/.test(ua)?2:0;tab(os);document.documentElement.classList.add("ready");
$("copy").addEventListener("click",function(){var b=$("copy"),done=function(t){b.textContent=t;setTimeout(function(){b.textContent="複製"},1600)};
  if(navigator.clipboard&&navigator.clipboard.writeText)navigator.clipboard.writeText($("brew").textContent).then(function(){done("已複製")},function(){done("請手動複製")});else done("請手動複製")});

/* 校樣：[錯, 對] 是停頓前後的實測輸出，其餘是串場文字 */
var ST=[["「這間店的蛋糕很好吃，你要不要",["常常","嚐嚐","前文「這間店的蛋糕很好吃」讓「常常看」在停頓重排時改選為「嚐嚐看」。"],"看？」她把盤子推過來。"],["隔壁桌的阿伯沒有理我們。他一邊聊天一邊吃飯，他吃太快食物卡進",["企","氣","前文「吃太快食物卡進」讓「企管」在停頓時經會意小模型重排為「氣管」。"],"管",["殼","咳","承接前文「食物卡進氣管」，「殼了好久」同步重排為「咳了好久」。"],"了好久，整間店的人都回頭看。"],["那天晚上，我失眠了一",["頁","夜","「失眠了一頁」與「失眠了一夜」同音，會意小模型從前 8 名候選中選出「一夜」。"],"。不知道是因為咖啡，還是因為那塊蛋糕。"]];
var stage="one",found=0,miss=0,t0=0,bads=[],story=$("story"),R=["M62 4C28-2 3 22 3 52s24 47 50 45 45-22 44-50S74 5 44 6","M40 3C10 6-1 34 4 60s30 42 56 36 41-34 36-60S62 0 33 8","M70 7C40-6 6 14 3 46s18 52 48 51 48-20 46-52S78 6 52 3","M34 5C8 12 0 40 6 64s34 38 60 31 36-40 29-64S58-3 28 9"];
/* 紅圈照元素的實際大小畫，線寬不變形，一筆的長度也才準 */
function fit(g){var r=g.getBoundingClientRect(),p=g.firstElementChild,i=0;if(!r.width||!r.height)return;var d=p._d||(p._d=p.getAttribute("d"));g.setAttribute("viewBox","0 0 "+r.width.toFixed(1)+" "+r.height.toFixed(1));p.setAttribute("d",d.replace(/-?[0-9]+/g,function(n){return " "+(n*(i++%2?r.height:r.width)/100).toFixed(2)}))}
function fitAll(){document.querySelectorAll(".ring,.lasso").forEach(fit)}
window.addEventListener("resize",fitAll);
function ring(k){var g=sv("svg",{"class":"ring",viewBox:"0 0 100 100",preserveAspectRatio:"none","aria-hidden":"true"});g.appendChild(sv("path",{pathLength:"1",d:R[k%4]}));return g}
function say(h,t){var o=$("say");clear(o);o.appendChild(el("em","",h));o.appendChild(document.createTextNode(t))}
function build(){clear(story);bads=[];ST.forEach(function(p){var q=el("p");p.forEach(function(x){
  if(typeof x==="string"){Array.from(x).forEach(function(c){var o=el("span","c k",c);o._c=c;o.addEventListener("click",function(){wrong(o,c)});q.appendChild(o)});return}
  var b=el("span","c bad"+(x[0].length>1?" w2":"")),k=bads.length;b.style.setProperty("--d",k);var u=el("span","w");Array.from(x[0]).forEach(function(c){u.appendChild(el("span","k",c))});b.appendChild(u);b.appendChild(ring(k));b.appendChild(el("i","",x[1]));b._x=x;bads.push(b);
  b.addEventListener("click",function(){hit(b)});q.appendChild(b)});story.appendChild(q)});all=Array.from(story.querySelectorAll(".c"));fitAll()}
var all=[],cc=0;
function rove(i){all.forEach(function(o,j){o.tabIndex=j===i?0:-1});cc=i}
function near(o,d){var r=o.getBoundingClientRect(),x=r.left+r.width/2,y=r.top+r.height/2,L=[],m=1e9,best=null,bs=1e9;all.forEach(function(q){var t=q.getBoundingClientRect(),dx=(t.left+t.width/2-x)*d;if(dx>r.width*.8){L.push([q,dx,Math.abs(t.top+t.height/2-y)]);m=Math.min(m,dx)}});L.forEach(function(o){if(o[1]<m+r.width*.6&&o[2]<bs){bs=o[2];best=o[0]}});return best}
story.addEventListener("keydown",function(e){if(stage!=="one")return;var o=e.target.closest(".c"),i=all.indexOf(o),n=null;if(i<0)return;
  if(e.key==="ArrowDown")n=all[i+1];else if(e.key==="ArrowUp")n=all[i-1];else if(e.key==="ArrowLeft")n=near(o,-1);else if(e.key==="ArrowRight")n=near(o,1);else if(e.key==="Enter"||e.key===" "){e.preventDefault();if(o._x)hit(o);else wrong(o,o._c);return}else return;
  e.preventDefault();if(n){rove(all.indexOf(n));n.focus()}});
function wrong(o,c){if(stage!=="one"||/[，。？「」]/.test(c))return;miss++;o.classList.remove("no");void o.offsetWidth;o.classList.add("no");say("「"+c+"」沒有錯。",found<4?"再往前後句讀一遍，單獨看很合理、放進整句卻怪怪的同音字最可疑。":"四處都已經找到了。")}
function hit(b){if(stage!=="one"||b.classList.contains("hit"))return;b.classList.add("hit");b.setAttribute("aria-label",b._x[0]+"，已改成"+b._x[1]);found++;undot();
  if(found<4){say("抓到「"+b._x[0]+"→"+b._x[1]+"」（"+found+"／4）。",b._x[2]);return}
  var n=Math.max(1,Math.round((Date.now()-t0)/1000));say("四處全數校畢！",(n<=180?(again?"從重新校算起 ":"從翻開這一頁算起 ")+n+" 秒，":"")+(miss?"點錯 "+miss+" 次":"一次都沒點錯")+"。善解不需要你逐字回頭找，只要停手那一刻就會自動改好這四處。");$("recto").classList.add("ok");$("hint").disabled=true}
function undot(){story.querySelectorAll(".dot").forEach(function(o){o.classList.remove("dot")})}
function to(k){stage=k;story.className="story "+k;press($("st"),function(b){return b.getAttribute("data-k")===k});undot();if(k!=="one")all.forEach(function(o){o.classList.remove("no")});$("recto").classList.toggle("ok",k==="clean"||k==="one"&&found===4);$("hint").disabled=k!=="one"||found===4;
  if(k==="one"){all.forEach(function(o){o.setAttribute("role","button")});rove(cc)}else all.forEach(function(o){o.removeAttribute("tabindex");o.removeAttribute("role")});
  bads.forEach(function(b){b.setAttribute("aria-label",k==="clean"?b._x[1]:b.classList.contains("hit")||k==="two"?b._x[0]+"，改成"+b._x[1]:b._x[0])});
  if(k==="one"){if(found===4)say("四處全數校畢！","按「清樣・完稿」看乾淨的句子。");else say("開始初校：","直接點直排稿紙裡有問題的字，找出四處藏在句子裡的同音錯字。鍵盤可以用方向鍵走。")}
  else if(k==="two")say("紅筆校過：","四處朱紅圈註皆為善解停頓重排時讀懂前文後改好的實測輸出。");else say("清樣完稿：","這就是你在電腦上實際送出的乾淨句子，不必回頭逐一刪改。")}
function redo(){found=miss=0;t0=Date.now();build();to("one")}
$("st").querySelectorAll("button").forEach(function(b){b.addEventListener("click",function(){to(b.getAttribute("data-k"))})});
var again=false;$("redo").addEventListener("click",function(){again=true;redo()});
$("hint").addEventListener("click",function(){undot();var b=bads.filter(function(x){return!x.classList.contains("hit")})[0];if(!b)return;var o=[b],p=b,n=b;for(var i=0;i<3;i++){if(p&&(p=p.previousElementSibling))o.push(p);if(n&&(n=n.nextElementSibling))o.push(n)}o.forEach(function(x){if(!x.classList.contains("hit"))x.classList.add("dot")});say("提示：","錯字就在加了紅點的這幾個字裡，往前後句再讀一遍。")});
redo();
/* 打字節奏：每個字的間隔略有長短，標點後停一下。點字、按鈕或鍵盤一碰首屏就整段顯示，那一下操作照常生效 */
var TYPE={start:600,key:28,sway:18,comma:110,stop:190,para:150};
(function(){if(!window.matchMedia||!matchMedia("(prefers-reduced-motion:no-preference)").matches)return;
  var t=TYPE.start,K=Array.from(story.querySelectorAll(".k")),box=document.querySelector(".stagebox"),ev=["click","keydown","focusin"],timer=0;
  K.forEach(function(k,i){var c=k.textContent,n=K[i+1],g=TYPE.key+Math.round(TYPE.sway*Math.abs(Math.sin(i*2.4)));if(/[，]/.test(c))g+=TYPE.comma;if(/[。？]/.test(c))g+=TYPE.stop;if(n&&n.closest("p")!==k.closest("p"))g+=TYPE.para;k.style.setProperty("--t",t+"ms");k.style.setProperty("--g",g+"ms");t+=g});
  K[K.length-1].classList.add("end");
  function done(){clearTimeout(timer);story.classList.remove("typing","hold");ev.forEach(function(e){box.removeEventListener(e,done,true)})}
  function go(){story.classList.remove("hold");timer=setTimeout(done,t+2000)}
  ev.forEach(function(e){box.addEventListener(e,done,true)});story.classList.add("typing");
  if(document.hidden){story.classList.add("hold");document.addEventListener("visibilitychange",go,{once:true})}else go()})();
/* 目前讀到哪一章 */
(function(){var links={},secs=Array.from(document.querySelectorAll("section,.spread")),wait=0;document.querySelectorAll(".bar nav a[href^='#']").forEach(function(a){links[a.getAttribute("href").slice(1)]=a});
  function now(){wait=0;var y=window.innerHeight*.35,c="";secs.forEach(function(q){if(q.getBoundingClientRect().top<=y)c=q.id});if(window.innerHeight+window.scrollY>=document.documentElement.scrollHeight-4)c=secs[secs.length-1].id;Object.keys(links).forEach(function(k){if(k===c)links[k].setAttribute("aria-current","true");else links[k].removeAttribute("aria-current")})}
  window.addEventListener("scroll",function(){if(!wait)wait=setTimeout(now,80)},{passive:true});window.addEventListener("resize",now);now()})();
/* 補字：紅筆畫過哪幾個字就圈哪幾個，也能點選或用鍵盤 */
var SS=[["我在閱心書店等你","ㄨㄛˇ ㄗㄞˋ ㄩㄝˋ ㄒㄧㄣ ㄕㄨ ㄉㄧㄢˋ ㄉㄥˇ ㄋㄧˇ","閱","心"],["明天約林先生開會","ㄇㄧㄥˊ ㄊㄧㄢ ㄩㄝ ㄌㄧㄣˊ ㄒㄧㄢ ㄕㄥ˙ ㄎㄞ ㄏㄨㄟˋ","林","生"]],sn=0,A=null,sel=null,curs=0,kept=[],box=$("chars"),drawn=false;
function W(){return Array.from(SS[sn][0])}function Z(){return SS[sn][1].split(" ")}
function word(){return W().slice(sel[0],sel[1]+1).join("")}
function chars(){clear(box);W().forEach(function(c,i){var b=el("button","",c);b.type="button";b.setAttribute("aria-label",c+"，"+Z()[i]);
  b.addEventListener("click",function(){if(drawn){drawn=false;return}curs=i;if(A===i){A=sel=null}else if(A==null){A=i;sel=[i,i]}else{sel=[Math.min(A,i),Math.max(A,i)];A=null}mk()});
  b.addEventListener("keydown",function(e){var d=e.key==="ArrowLeft"?-1:e.key==="ArrowRight"?1:0;if(d){e.preventDefault();var n=Math.max(0,Math.min(W().length-1,i+d));if(e.shiftKey){if(A==null)A=i;sel=[Math.min(A,n),Math.max(A,n)]}else{A=null;sel=null}curs=n;mk();box.children[n].focus({preventScroll:true})}
    else if(e.key==="Enter"&&sel&&sel[1]>sel[0]){e.preventDefault();addw()}else if(e.key==="Escape"){A=sel=null;mk()}});box.appendChild(b)});mk()}
function mk(t){var bs=Array.from(box.querySelectorAll("button")),old=box.querySelector(".lasso");if(old)old.remove();
  bs.forEach(function(b,i){var on=sel&&i>=sel[0]&&i<=sel[1];b.className=on?"in":"";b.setAttribute("aria-pressed",String(!!on));b.tabIndex=i===curs?0:-1});
  if(sel&&sel[1]>sel[0]){var n=W().length,g=sv("svg",{"class":"lasso",viewBox:"0 0 100 100",preserveAspectRatio:"none","aria-hidden":"true"});g.style.left=sel[0]/n*100+"%";g.style.width=(sel[1]-sel[0]+1)/n*100+"%";g.appendChild(sv("path",{pathLength:"1",d:R[sel[0]%4]}));box.appendChild(g);fit(g)}
  $("wm").textContent=t||(!sel?"在稿紙上點起點與終點（例如「"+SS[sn][2]+"」到「"+SS[sn][3]+"」），拖曳或按住 Shift＋方向鍵圈選。":sel[0]===sel[1]?"已選「"+W()[sel[0]]+"」，再點另一個字就能圈成 2 至 8 字的自訂詞。":"已圈選「"+word()+"」（"+Z().slice(sel[0],sel[1]+1).join(" ")+"），按 Enter 或下方按鈕收進自訂詞。")}
function addw(){if(!sel||sel[0]===sel[1]){mk("自訂詞需為 2 至 8 個字，請先圈出至少兩個相鄰的字。");return}var w=word(),z=Z().slice(sel[0],sel[1]+1).join(" "),dup=kept.indexOf(w)>=0,L=$("kept");
  if(!dup){if(!kept.length)clear(L);kept.push(w);var l=el("li");l.appendChild(el("b","",w));l.appendChild(el("span","",z));L.insertBefore(l,L.firstChild)}A=sel=null;mk(dup?"「"+w+"」已在你的自訂詞簿裡。":"「"+w+"」已收進示範詞簿。v1.4.0 起會存進本機的 userwords.tsv。")}
$("keep").addEventListener("click",addw);$("drop").addEventListener("click",function(){A=sel=null;mk()});$("other").addEventListener("click",function(){sn=1-sn;A=sel=null;curs=0;chars()});chars();
(function(){var pad=$("pad"),pts=null,ink=$("ink");
  function at(e){var b=pad.getBoundingClientRect();return[e.clientX-b.left,e.clientY-b.top]}
  pad.addEventListener("pointerdown",function(e){if(e.button)return;pts=[at(e)];drawn=false;ink.setAttribute("d","")});
  window.addEventListener("pointermove",function(e){if(!pts)return;var p=at(e),q=pts[pts.length-1];if(Math.hypot(p[0]-q[0],p[1]-q[1])<3)return;pts.push(p);if(Math.abs(p[0]-pts[0][0])>12){if(A!=null||sel){A=sel=null;mk()}ink.setAttribute("d","M"+pts.map(function(o){return o[0].toFixed(1)+" "+o[1].toFixed(1)}).join("L"))}});
  function end(e){if(!pts)return;var P=pts;pts=null;ink.setAttribute("d","");if(e.type==="pointercancel")return;P.push(at(e));var xs=P.map(function(o){return o[0]}),lo=Math.min.apply(0,xs),hi=Math.max.apply(0,xs);if(hi-lo<=12)return;var pl=pad.getBoundingClientRect().left,got=[];
    Array.from(box.querySelectorAll("button")).forEach(function(b,i){var r=b.getBoundingClientRect(),m=r.left+r.width/2-pl;if(m>=lo&&m<=hi)got.push(i)});drawn=true;setTimeout(function(){drawn=false},0);A=null;sel=got.length?[got[0],got[got.length-1]]:null;if(sel&&sel[0]===sel[1])A=sel[0];if(sel)curs=sel[1];mk(got.length?"":"沒有圈到字，再畫大一點。")}
  window.addEventListener("pointerup",end);window.addEventListener("pointercancel",end)})();
/* 平裝與精裝：圖與表取第一趟，說明列兩趟 */
var SAY={macOS:function(m,c,f){return m.v+" 在 macOS 真 App 打字中 RSS 為 "+both(c[0])+" MiB（phys_footprint "+both(c[1])+" MiB），停手 100 秒後"+(f?"為 ":"降至 ")+both(c[2])+" MiB（phys_footprint "+both(c[3])+" MiB）。"},
  Windows:function(m,c,f){return m.v+" 在 Windows 打完字時，背景程式工作集為 "+both(c[0])+" MiB（私有 "+both(c[1])+" MiB）。閒置 60 秒後"+(f?"同樣":"")+"把工作集交還系統，停手 100 秒後降至 "+both(c[2])+" MiB（私有 "+both(c[3])+" MiB）。"},
  Linux:function(m,c){return m.v+" 在 Linux 打字中，引擎 RSS 為 "+both(c[0])+" MiB，停手後降至 "+both(c[2])+" MiB。Linux 一律記憶體優先，沒有速度優先開關。"}};
function one1(c){return c&&c.map(function(r){return r&&r[0]})}
var PF=MEMORY.map(function(m){return{n:m.n,u:m.u,u2:m.u2,a:one1(m.a),b:one1(m.b),t:[SAY[m.n](m,m.a,0),m.b&&SAY[m.n](m,m.b,1)]}}),pf=os;
var MM=["記憶體優先（預設）：詞庫與模型檔用到哪一段才讀哪一段。","速度優先：打字時詞庫與模型檔留在記憶體裡，省去按需讀檔等待。"],ms=Array.from(document.querySelectorAll("input[name=m]"));
function shelf(){var p=PF[pf],k=p.b?92/(+p.a[0]+ +p.b[0]):0,sp=$("sp"),mp=$("mp");press($("pf"),function(b){return b.textContent===p.n});
  mp.style.flex="0 1 "+(p.b?p.a[0]*k:25)+"%";sp.style.flex="0 1 "+(p.b?p.b[0]*k:67)+"%";sp.classList.toggle("off",!p.b);ms[1].disabled=!p.b;if(!p.b)ms[0].checked=true;
  [[mp,p.a],[sp,p.b]].forEach(function(q){var i=q[0].querySelector("i");clear(i);if(q[1]){i.appendChild(document.createTextNode(q[1][0]));i.appendChild(el("br"));i.appendChild(document.createTextNode("MiB"))}});sp.querySelector("b").textContent=p.b?"精裝・速度優先":"沒有這個開關";
  var s=ms[1].checked?1:0;$("mm").textContent=MM[s]+p.t[s]}
PF.forEach(function(p,i){var b=el("button","",p.n);b.type="button";b.addEventListener("click",function(){pf=i;shelf()});$("pf").appendChild(b)});
ms.forEach(function(r){r.addEventListener("change",shelf)});shelf();
(function(){var t=$("tri"),h=el("thead"),r=el("tr"),bd=el("tbody"),H=["平台與模式","打字中","停手後","每鍵延遲","語意重排延遲"];H.forEach(function(x){var c=el("th","",x);c.scope="col";r.appendChild(c)});h.appendChild(r);t.appendChild(h);
  PF.forEach(function(p){[[p.a,"記憶體優先"],[p.b,"速度優先"]].forEach(function(m,k){var q=el("tr",k?"":"g"),c=el("th","",p.n);c.scope="row";c.appendChild(el("small","",m[1]));q.appendChild(c);
    if(!m[0]){var o=el("td","","沒有這個開關");o.colSpan=4;q.appendChild(o);bd.appendChild(q);return}
    [0,2].forEach(function(j){var d=el("td","",m[0][j]+" MiB");d.setAttribute("data-l",H[j?2:1]);d.appendChild(el("small","",p.u+(m[0][j+1]?"，"+p.u2+" "+m[0][j+1]:"")));q.appendChild(d)});
    [3,4].forEach(function(j){var d=el("td");d.setAttribute("data-l",H[j]);var key=p.n+(k?"b":"a"),L=(LATENCY[key]||[])[j-3],nt=(LATENCY_NOTE[p.n]||[])[j-3];d.textContent=L==null?"—":L+" ms";if(L!=null&&nt)d.appendChild(el("small","",nt));else if(L==null)d.appendChild(el("small","",key==="Windowsb"&&j===3?"低記憶體干擾未列":"未單獨量測"));q.appendChild(d)});bd.appendChild(q)})});t.appendChild(bd)})();
/* 勘誤表：回報錯字那一份還錯幾句。[版本, 聊天, 書面] */
var E=[],em=1,PW=0;
function left(e,m){return e[m]==null?"沒有量":"錯 "+e[m]+" 句"}
function plot(first){var h=$("plot"),W2=Math.max(300,h.clientWidth||640),H=300,L=34,B=34,T=26,n=E.length,g=(W2-L)/n,bw=Math.min(24,g*.62),Y=function(v){return T+(1-v/80)*(H-T-B)};PW=h.clientWidth;clear(h);
  var s=sv("svg",{viewBox:"0 0 "+W2+" "+H,width:W2,height:H,role:"group","aria-label":"長條圖：80 句裡打錯的句數"});
  [0,20,40,60,80].forEach(function(v){s.appendChild(sv("line",{x1:L,x2:W2,y1:Y(v),y2:Y(v),stroke:"var(--rule)"}));s.appendChild(sv("text",{x:L-8,y:Y(v)+4,"text-anchor":"end"},v))});
  E.forEach(function(e,i){var x=L+g*i+(g-bw)/2,last=i===n-1,c=sv("g",{tabindex:"0",role:"img"});c.appendChild(sv("rect",{x:L+g*i,y:T,width:g,height:H-T-B,fill:"transparent"}));var b=sv("rect",{"class":"b",x:x,width:bw,rx:2,fill:last?"var(--red)":"var(--ink)",opacity:last?1:.8});c.appendChild(b);c._b=b;
    var show=function(){var t=$("tip"),v=e[em];t.textContent=e[0]+"，"+left(e,em)+(v==null?"":"，對 "+(80-v)+" 句");t.style.transform="translate("+Math.max(0,Math.min(W2-230,x-90))+"px,"+(h.offsetTop+Y(v)-48)+"px)";t.classList.add("on")},hide=function(){$("tip").classList.remove("on")};
    c.addEventListener("pointerenter",show);c.addEventListener("pointerleave",hide);c.addEventListener("focus",show);c.addEventListener("blur",hide);s.appendChild(c);
    if(!i||last){c._t=sv("text",{"class":"v",x:x+bw/2,"text-anchor":"middle"});s.appendChild(c._t);s.appendChild(sv("text",{x:last?W2:L,y:H-8,"text-anchor":last?"end":"start"},e[0]))}
    c._u=function(){var v=e[em]||0;b.setAttribute("y",Y(v));b.setAttribute("height",Y(0)-Y(v));b.style.y=Y(v)+"px";b.style.height=Y(0)-Y(v)+"px";c.setAttribute("aria-label",e[0]+"，"+left(e,em));if(c._t){c._t.setAttribute("y",Y(v)-8);c._t.textContent=e[em]==null?"—":v}};c._u()});h.appendChild(s);upd()}
function upd(){$("plot").querySelectorAll("g").forEach(function(c){c._u()});press($("mode2"),function(b){return +b.getAttribute("data-m")===em});var k=E.filter(function(e){return e[em]!=null}),z=k[k.length-1];if(E.length)$("et").textContent=(em===1?"聊天":"書面")+"設定："+(z?k[0][0]+" 錯 "+k[0][em]+" 句，到 "+z[0]+" 剩 "+z[em]+" 句。":"沒有量")}
$("mode2").querySelectorAll("button").forEach(function(b){b.addEventListener("click",function(){em=+b.getAttribute("data-m");upd()})});
upd();BENCH.then(function(v){E=v.map(function(r){return[r[0]].concat([r[4],r[5]].map(function(x){return x==null?null:80-x}))});plot();window.addEventListener("resize",function(){if($("plot").clientWidth===PW)return;var g=Array.from($("plot").querySelectorAll("g")).indexOf(document.activeElement);plot();if(g>=0)$("plot").querySelectorAll("g")[g].focus({preventScroll:true})});
  var t=$("vt"),r=el("tr");["版本","聊天仍錯句數","書面仍錯句數"].forEach(function(x){r.appendChild(el("th","",x))});t.appendChild(r);E.slice().reverse().forEach(function(e){var q=el("tr");[e[0]].concat([e[1],e[2]].map(function(x){return x==null?"沒有量":x+"／80 句"})).forEach(function(x){q.appendChild(el("td","",x))});t.appendChild(q)})},function(){$("et").textContent=MISSING;$("vt").closest("details").hidden=true});
})();

/* 互動評測。數字來源：各版＝site/data/bench.json 套件 v2（每版最後一次量測）；跨輸入法＝site/benchmark.html；記憶體模式＝site/how.html */
(function(){
var host=document.getElementById("aa");if(!host)return;
var NS="http://www.w3.org/2000/svg",P1=document.createElement("div"),P2=document.createElement("div");P1.className=P2.className="aa-panel";var P0=document.createElement("div");P0.className="aa-panel";host.appendChild(P0);host.appendChild(P2);host.appendChild(P1);
function E(t,c,x){var e=document.createElement(t);if(c)e.className=c;if(x!=null)e.textContent=x;return e}
function G(t,a,x){var e=document.createElementNS(NS,t);for(var k in a)e.setAttribute(k,a[k]);if(x!=null)e.textContent=x;return e}
function wipe(n){while(n.firstChild)n.removeChild(n.firstChild)}
function add(p){for(var i=1;i<arguments.length;i++)p.appendChild(arguments[i]);return p}
var pct=function(a,n){return(Math.round(a/n*1000+1e-9)/10).toFixed(1)+"%"};
function group(label,items,cur,on){var g=E("div","aa-set");g.setAttribute("role","group");g.setAttribute("aria-label",label);if(label)g.appendChild(E("span","",label));
  items.forEach(function(it){var b=E("button",it.wait?"wait":"",it.t);b.type="button";b.setAttribute("aria-pressed",String(it.k===cur));
    b.addEventListener("click",function(){g.querySelectorAll("button").forEach(function(o){o.setAttribute("aria-pressed",String(o===b))});on(it.k)});g.appendChild(b)});return g}

/* ── 散點圖 ── 橫軸為 macOS 真 App 打字中尖峰 phys_footprint（預設記憶體優先，取自 site/how.html 實測表，v1.2.2 起）；縱軸取自 BENCH */
var MAC=MEMORY[0],WIN=MEMORY[1],LNX=MEMORY[2],trin=E("p","sub"),TRI="macOS "+MAC.a[0][0]+" MiB（"+MAC.v+"，RSS；phys_footprint "+MAC.a[1][0]+" MiB），Windows "+WIN.a[0][0]+" MiB（"+WIN.v+"，工作集），Linux "+LNX.a[0][0]+" MiB（"+LNX.v+"，引擎 RSS）。";
var APP_FP={"v1.2.2":59.8,"v1.3.0":65.3,"v1.3.1":58.1,"v1.3.2":41.3};APP_FP[MAC.v]=+MAC.a[1][0];
var ALL=[],V=ALL;
var YS=[{k:2,n:302,t:"開發集・聊天"},{k:3,n:302,t:"開發集・書面"},{k:4,n:80,t:"回報錯字・聊天"},{k:5,n:80,t:"回報錯字・書面"}];
var PK=[["全部 19 類",5255,5700],["真實 4 類",1094,1200],["生成 15 類",4161,4500],["帶前文",5318,5700]],PKM=[132.4,60.6],PKN=["善解 v1.3.2","Project Key v0.21.5","蘋果注音 macOS 27","唯音 5.2.3"];
var PK5=[[5255,4861,5053,4272,3179],[1094,1005,1045,869,658],[4161,3856,4008,3403,2521],[5318,4954,5148,4261,3179]];
var yi=0,log=false,src="own",failed=false,lock=0,pinned="",hov=null;
add(P1,E("h3","","效率前沿：記憶體越省，整句越準"),E("p","sub","越靠左上代表同時省記憶體（macOS 真 App phys_footprint）且整句正確率高。點選任意版本鎖定，或聚焦後以鍵盤左右鍵逐版查看。"));
var bar=add(E("div","aa-bar"),
  group("資料組",[{k:"own",t:"善解各版"},{k:"pk",t:"各家輸入法（記憶體補測中）",wait:true}],src,function(k){src=k;scat()}),
  group("縱軸",YS.map(function(y,i){return{k:i,t:y.t}}),0,function(k){yi=k;scat()}),
  group("橫軸",[{k:0,t:"線性"},{k:1,t:"對數"}],0,function(k){log=!!k;scat()}));
var plot=E("div","aa-plot"),area=E("div"),tip=E("div","aa-tip"),read=E("p","aa-read");read.setAttribute("aria-live","polite");
var leg=E("div","aa-leg");[["--aa-hl","鎖定／檢視版本"],["--aa-cmp","最接近對照版"],["--aa-mute","其餘版本"],["","Pareto 效率前沿"]].forEach(function(p){var q=E("span"),i=E("i",p[0]?"":"l");if(p[0])i.style.background="var("+p[0]+")";add(q,i,document.createTextNode(p[1]));leg.appendChild(q)});
add(P1,bar,leg,add(plot,area,tip),read,trin);
function front(){ /* 沒有任何一點同時比它省又比它準，才在前沿上 */
  var k=YS[yi].k;return V.map(function(_,i){return i}).filter(function(i){return!V.some(function(q,j){return j!==i&&q[7]<=V[i][7]&&q[k]>=V[i][k]&&(q[7]<V[i][7]||q[k]>V[i][k])})}).sort(function(a,b){return V[a][7]-V[b][7]})}
function near(i,xy){var o=V.map(function(_,j){return j}).filter(function(j){return j!==i});o.sort(function(a,b){var d=function(j){return Math.hypot(xy[j][0]-xy[i][0],xy[j][1]-xy[i][1])};return d(a)-d(b)});return o.slice(0,2)}
function scat(){
  wipe(area);tip.classList.remove("on");trin.textContent=(src==="pk"?"善解目前的公開數字，打字中：":"圖上橫軸為 macOS 真 App 打字中尖峰 phys_footprint（活動監視器「記憶體」欄，預設記憶體優先，v1.2.2 起同條件實測；更早版本的舊量法重播 RSS 見下方明細表）。三平台最新實測：")+TRI;
  if(src==="pk"){var w=E("div","aa-wait");add(w,E("b","","其餘三家輸入法的同機記憶體還在補測"),E("p","","善解 "+PKV+"（不給前文 "+pct(PK[0][1],PK[0][2])+"，峰值 RSS "+PKM[0].toFixed(1)+" MiB、footprint "+PKM[1].toFixed(1)+" MiB）與 v1.3.2 均已量完。Project Key、蘋果注音與唯音的 5,700 句正確率已列於下方排行與矩陣，同機記憶體峰值補測完成後就能畫出跨輸入法的前沿。"));
    area.appendChild(w);read.textContent="各輸入法都量 RSS 與 phys_footprint；有好幾個程序的輸入法，把各程序的峰值加總。";return}
  if(!ALL.length){read.textContent=failed?MISSING:"正在讀取各版數字。";return}
  var y=YS[yi];V=ALL.filter(function(v){return v[7]!=null&&v[y.k]!=null});if(!V.length){read.textContent="這個設定沒有量。";return}lock=V.length-1;V.forEach(function(v,i){if(v[0]===pinned)lock=i});hov=null;
  var W=Math.max(300,plot.clientWidth||900),small=W<600,H=small?360:440,L=50,R=small?22:36,T=30,B=54;
  var vals=V.map(function(v){return v[y.k]/y.n*100}),minV=Math.min.apply(0,vals),step=y.n===80?5:2;
  var lo=Math.max(0,Math.floor((minV-step)/step)*step),hi=100;
  var x0=20,x1=75,X=function(m){var f=log?Math.log(m/x0)/Math.log(x1/x0):(m-x0)/(x1-x0);return L+f*(W-L-R)},Y=function(p){return T+(hi-p)/(hi-lo)*(H-T-B)};
  var s=G("svg",{viewBox:"0 0 "+W+" "+H,width:W,height:H,tabindex:"0",role:"img","aria-label":"散點圖：善解 "+V.length+" 個版本的 macOS 真 App phys_footprint 與"+y.t+"整句正確率。用左右鍵逐版查看，按 Enter 鎖定。"});
  var defs=G("defs",{}),mkArr=G("marker",{id:"aa-arr",viewBox:"0 0 8 8",refX:"7",refY:"4",markerWidth:"6",markerHeight:"6",orient:"auto-start-reverse"});mkArr.appendChild(G("path",{d:"M1 1.5L7 4L1 6.5",fill:"none",stroke:"var(--aa-mute)","stroke-width":"1.4","stroke-linecap":"round","stroke-linejoin":"round"}));defs.appendChild(mkArr);s.appendChild(defs);
  for(var g=lo;g<=hi;g+=step){s.appendChild(G("line",{x1:L,x2:W-R,y1:Y(g),y2:Y(g),stroke:"var(--aa-rule)","stroke-width":1,opacity:.55}));s.appendChild(G("text",{x:L-9,y:Y(g)+4,"text-anchor":"end"},g+(g===hi?"%":"")))}
  [20,30,40,50,60,70].forEach(function(m){s.appendChild(G("line",{x1:X(m),x2:X(m),y1:H-B,y2:H-B+6,stroke:"var(--aa-ink2)"}));s.appendChild(G("text",{x:X(m),y:H-B+22,"text-anchor":"middle"},m))});
  s.appendChild(G("text",{x:W-R,y:H-8,"text-anchor":"end"},"macOS 真 App 打字中 phys_footprint 尖峰（MiB"+(log?"，對數":"")+"）"));
  var xy=V.map(function(v,i){return[X(v[7]),Y(vals[i])]}),F=front();
  var d="M"+xy[F[0]][0]+" "+(H-B)+"L"+xy[F[0]][0]+" "+xy[F[0]][1];F.forEach(function(i,n){if(n)d+="L"+xy[i][0]+" "+xy[F[n-1]][1]+"L"+xy[i][0]+" "+xy[i][1]});d+="L"+(W-R)+" "+xy[F[F.length-1]][1];
  for(var ti=0;ti<xy.length-1;ti++){var p1=xy[ti],p2=xy[ti+1],dx=p2[0]-p1[0],dy=p2[1]-p1[1],len=Math.hypot(dx,dy);if(len>16){var u=11/len;s.appendChild(G("line",{x1:(p1[0]+dx*u).toFixed(1),y1:(p1[1]+dy*u).toFixed(1),x2:(p2[0]-dx*u).toFixed(1),y2:(p2[1]-dy*u).toFixed(1),stroke:"var(--aa-mute)","stroke-width":1.5,opacity:.7,"marker-end":"url(#aa-arr)"}))}}
  s.appendChild(G("path",{d:d,fill:"none",stroke:"var(--aa-hl)","stroke-width":2.2,"stroke-dasharray":"8 6","stroke-linejoin":"round",opacity:.85}));
  var fixed=[],fy=Math.max(T+12,xy[F[F.length-1]][1]-10),fl=G("text",{"class":"nm",x:W-R,y:fy,"text-anchor":"end"},"效率前沿");s.appendChild(fl);fixed.push([fl,W-R-26,fy]);
  var ring=G("g",{}),dots=[];
  xy.forEach(function(p,i){var c=G("circle",{cx:p[0],cy:p[1],r:6.5,stroke:"var(--aa-bg)","stroke-width":2});dots.push(c);s.appendChild(c)});s.appendChild(ring);
  /* 每個版本的靜態標籤位置錯開，避免壓線或互撞 */
  var pos={"v1.2.2":[0,24,"middle"],"v1.3.0":[0,-15,"middle"],"v1.3.1":[-10,-15,"end"],"v1.3.2":[0,24,"middle"]};pos[MAC.v]=[0,-22,"middle"];
  V.forEach(function(v,i){var o=pos[v[0]]||[0,24,"middle"],n=xy[i],x=Math.max(L+16,Math.min(W-R-16,n[0]+o[0])),yy=n[1]+o[1];
    /* 若標籤會壓到效率前沿的水平延伸線，改放到點下方 */
    if(Math.abs(yy-xy[F[F.length-1]][1])<14&&x>=xy[F[F.length-1]][0]-12)yy=n[1]+24;
    var e=G("text",{x:x,y:yy,"text-anchor":o[2]},v[0]);s.appendChild(e);fixed.push([e,x,yy])});
  function paint(a){wipe(ring);var nb=near(a,xy);dots.forEach(function(c,i){c.setAttribute("fill",i===a?"var(--aa-hl)":nb.indexOf(i)>=0&&lock===a?"var(--aa-cmp)":"var(--aa-mute)");c.setAttribute("r",i===a?9:6.5)});
    ring.appendChild(G("circle",{cx:xy[a][0],cy:xy[a][1],r:14,fill:"none",stroke:"var(--aa-hl)","stroke-width":2}));
    var o=pos[V[a][0]]||[0,-20,"middle"],ax=Math.max(L+24,Math.min(W-R-24,xy[a][0]+o[0])),ay=xy[a][1]+(o[1]>0?28:o[1]<0?-18:5),an=o[2];
    if(Math.abs(ay-xy[F[F.length-1]][1])<14&&ax>=xy[F[F.length-1]][0]-12){ay=xy[a][1]+28;ax=xy[a][0];an="middle"}
    ring.appendChild(G("text",{"class":"nm",x:ax,y:ay,"text-anchor":an},V[a][0]));
    fixed.forEach(function(q){q[0].setAttribute("opacity",q[0].textContent===V[a][0]||(Math.abs(q[1]-ax)<54&&Math.abs(q[2]-ay)<18)?0:1)})}
  function say(a){var v=V[a],nb=near(a,xy);read.textContent=v[0]+"：macOS 真 App phys_footprint "+v[7].toFixed(1)+" MiB，"+y.t.replace("・","的")+"設定答對 "+v[y.k]+"／"+y.n+" 句（"+pct(v[y.k],y.n)+"）。最接近的是 "+nb.map(function(j){var q=V[j],m=q[7]-v[7],c=q[y.k]-v[y.k];return q[0]+"（"+(m>=0?"多":"少")+" "+Math.abs(m).toFixed(1)+" MiB，"+(c?(c>0?"多對 ":"少對 ")+Math.abs(c)+" 句":"答對句數相同")+"）"}).join("和 ")+"。"}
  function show(a){var v=V[a];wipe(tip);add(tip,E("b","",pct(v[y.k],y.n)+"，"+v[7].toFixed(1)+" MiB"),E("div","",v[0]+"，"+y.t+" "+v[y.k]+"／"+y.n+"（footprint）"));var r=(area.clientWidth||W)/W,x=Math.max(0,Math.min(W-235,xy[a][0]-110)),yy=xy[a][1]-86;if(yy<0)yy=xy[a][1]+24;tip.style.transform="translate("+x*r+"px,"+yy*r+"px)";tip.classList.add("on")}
  function find(e){var b=s.getBoundingClientRect(),px=(e.clientX-b.left)*W/(b.width||W),py=(e.clientY-b.top)*H/(b.height||H),m=0,md=1e9;xy.forEach(function(p,i){var q=Math.hypot(p[0]-px,p[1]-py);if(q<=md){md=q;m=i}});return md<46?m:null}
  s.addEventListener("pointermove",function(e){var a=find(e);hov=a;if(a==null){tip.classList.remove("on");paint(lock)}else{paint(a);show(a)}});
  s.addEventListener("pointerleave",function(){hov=null;tip.classList.remove("on");paint(lock)});
  s.addEventListener("click",function(e){var a=find(e);if(a!=null){lock=a;pinned=V[a][0];paint(a);say(a)}});
  s.addEventListener("focus",function(){hov=lock;show(lock)});s.addEventListener("blur",function(){tip.classList.remove("on");paint(lock);say(lock)});
  s.addEventListener("keydown",function(e){var a=hov==null?lock:hov;if(e.key==="ArrowRight")a=Math.min(V.length-1,a+1);else if(e.key==="ArrowLeft")a=Math.max(0,a-1);else if(e.key==="Enter"||e.key===" "){e.preventDefault();lock=a;pinned=V[a][0];paint(a);say(a);return}else return;e.preventDefault();hov=a;paint(a);show(a);say(a)});
  area.appendChild(s);paint(lock);say(lock)}
scat();BENCH.then(function(v){ALL=v.map(function(r){return r.concat([APP_FP[r[0]]!=null?APP_FP[r[0]]:null])});pinned=v[v.length-1][0];scat();table()},function(){failed=true;scat()});var ow=0;window.addEventListener("resize",function(){var w=plot.clientWidth;if(w!==ow){ow=w;var had=area.contains(document.activeElement);scat();if(had&&area.firstChild)area.firstChild.focus({preventScroll:true})}});
function mib(x){return x==null?"—":x.toFixed(1)}
function table(){var d=E("details"),t=E("table"),r=E("tr");add(d,E("summary","","展開全部 "+ALL.length+" 個版本的記憶體與正確率對照表"));["版本","真 App footprint（MiB）","重播聊天 RSS（MiB）","重播書面 RSS（MiB）"].concat(YS.map(function(y){return y.t})).forEach(function(x){r.appendChild(E("th","",x))});t.appendChild(r);
  ALL.slice().reverse().forEach(function(v){var q=E("tr");add(q,E("td","",v[0]),E("td","",mib(v[7])),E("td","",mib(v[1])),E("td","",mib(v[6])));YS.forEach(function(y){q.appendChild(E("td","",v[y.k]==null?"沒有量":v[y.k]+"／"+y.n))});t.appendChild(q)});
  var w=E("div","scroll");w.appendChild(t);t.className="mini";add(d,w);P1.appendChild(d)}

/* ── 排行榜 ── 五份公開集合答對句數；tag：o 開源、n 離線語意模型、s 純統計 */
var SETS=[["開發集",302],["打字測驗",76],["錯字回報",194],["難題集・聊天",293],["難題集・書面",345]];
var IME=[["善解 v1.4.0",[294,73,157,200,208],"on"],["善解 v1.4.0（無語意校正）",[273,72,133,171,177],"os"],["蘋果注音",[256,65,111,143,138],""],["小麥 3.1.1",[160,48,47,60,58],"os"],["自然 13.2.1",[201,46,70,88,83],""],["晶晶 3.4",[241,59,107,144,127],""],["唯音 5.2.3",[270,61,136,161,155],"os"],["唯音 5.2.3＋善解辭典",[220,64,103,114,129],"os"],["唯音 5.2.3＋善解模型",[286,67,155,183,184],"on"],["唯音 5.2.3＋善解辭典＋善解模型",[278,73,144,165,172],"on"],["唯音 5.1.4",[154,49,74,94,85],"os"],["唯音 5.1.4＋善解辭典",[220,64,103,114,129],"os"]];

var metric=0,filt="all",desc=true,A=0,Bx=2;
var two=E("div","aa-two"),lb=E("div"),du=E("div");add(P2,add(two,lb,du));
add(lb,E("h3","","12 組跨輸入法排行榜"),E("p","sub","同一套寬鬆對照判分、不給前文、錯一字整句不算。點選兩套輸入法即可正面對決。"));
var capRow=E("div","aa-bar"),items=SETS.map(function(s,i){return{k:i,t:s[0]}}).concat([{k:"rss",t:"記憶體 RSS"},{k:"mem",t:"記憶體 footprint"}]),pk=PK.map(function(p,i){return{k:"p"+i,t:p[0]}});
var g1=group("公開集合",items,0,function(k){one(g2);metric=k;board()}),g2=group("Project Key 5,700 句",pk,null,function(k){one(g1);metric=k;board()});
function one(g){g.querySelectorAll("button").forEach(function(b){b.setAttribute("aria-pressed","false")})}
add(capRow,g1,g2);
var fr=add(E("div","aa-bar"),group("篩選",[{k:"all",t:"全部"},{k:"o",t:"開源"},{k:"n",t:"離線語意模型"},{k:"s",t:"純統計"}],"all",function(k){filt=k;board()}));
var so=E("div","aa-set"),sb=E("button","","由高到低");sb.type="button";sb.addEventListener("click",function(){desc=!desc;board()});so.appendChild(sb);fr.appendChild(so);
var ul=E("ol","aa-list"),ln=E("p","sub");ln.style.marginTop=".7rem";add(lb,capRow,fr,ul,ln);
/* macOS 打字中的第一趟；只有善解有公開數字 */
var MEM=[["善解 "+MAC.v+"（記憶體優先）",+MAC.a[1][0],"on",+MAC.a[0][0]],["善解 "+MAC.v+"（速度優先）",+MAC.b[1][0],"on",+MAC.b[0][0]]];
var REST="Windows "+WIN.v+" 工作集為 "+WIN.a[0][0]+" 與 "+WIN.b[0][0]+" MiB（私有 "+WIN.a[1][0]+" 與 "+WIN.b[1][0]+" MiB），Linux "+LNX.v+" 引擎 RSS 為 "+LNX.a[0][0]+" MiB（一律記憶體優先）。";
function sp(n){return n+(/[0-9A-Za-z]$/.test(n)?" ":"")}
function board(){wipe(ul);var wait=typeof metric==="string"&&metric!=="mem"&&metric!=="rss";var im=metric==="mem"||metric==="rss";sb.textContent=im?(desc?"由少到多":"由多到少"):(desc?"由高到低":"由低到高");sb.disabled=wait;fr.querySelectorAll(".aa-set:first-child button").forEach(function(b){b.disabled=wait});
  if(im){var z=metric==="rss"?3:1,m=MEM.slice().sort(function(a,b){return desc?a[z]-b[z]:b[z]-a[z]});m.forEach(function(x){if(ok(x))row(x[0],x[z]/(z===3?340:70)*100,x[z].toFixed(1),"a",null,z===1?"RSS "+x[3].toFixed(1):"")});IME.forEach(function(x,i){if(i>1&&ok(x))row(x[0],null,"待測","",null)});
    ln.textContent=metric==="rss"?"單位 MiB，macOS 打字中整個程序的 RSS 峰值（"+MAC.v+" 實測），包含映射進來的詞庫與模型檔。速度優先約是記憶體優先的 "+(MEM[1][3]/MEM[0][3]).toFixed(1)+" 倍。"+REST:"單位 MiB，macOS 打字中 phys_footprint 峰值（"+MAC.v+" 實測）。footprint 不算映射進來的檔案，所以速度優先的數字較小；兩種模式實際佔用的差距要看 RSS，記憶體優先 "+MAC.a[0][0]+" MiB，速度優先 "+MAC.b[0][0]+" MiB。"+REST;return}
  if(wait){var qi=+metric.slice(1),z=PK[qi],names=["善解 "+PKV].concat(PKN),vals=PK5[qi],ord=names.map(function(_,i){return i}).sort(function(a,b){return(vals[b]-vals[a])*(desc?1:-1)});sb.disabled=false;
    ord.forEach(function(i){row(names[i],vals[i]/z[2]*100,pct(vals[i],z[2]),i===0?"a":i===2?"b":"",null)});
    ln.textContent=z[0]+"共 "+z[2].toLocaleString("en-US")+" 句，"+(metric==="p3"?"帶前文。":"不給前文。")+"善解 v1.4.0 與 v1.3.2 為本機真 App 實打（fair-eval 63b25fed）；Project Key v0.21.5、蘋果注音 macOS 27 與唯音 5.2.3 取自 Project Key 公開報告（d892935c）逐句輸出並以同套預設計分規則重算。";return}
  var ls=IME.map(function(x,i){return i}).filter(function(i){return ok(IME[i])});
  ls.sort(function(a,b){return(IME[b][1][metric]-IME[a][1][metric])*(desc?1:-1)});
  ls.forEach(function(i){var x=IME[i];row(x[0],x[1][metric]/SETS[metric][1]*100,pct(x[1][metric],SETS[metric][1]),i===A?"a":i===Bx?"b":"",i)});
  ln.textContent=SETS[metric][0]+"共 "+SETS[metric][1]+" 句，不給前文。"+(metric===2?"此集收錄善解早期使用者回報錯字，對善解有利。":"")}
function ok(x){return filt==="all"||x[2].indexOf(filt)>=0}
function row(n,w,v,c,i,u){var li=E("li"),b=E("button",c),t=E("span","tk"+(w==null?" wait":""));b.type="button";if(w!=null){var k=E("i");k.style.width=w+"%";t.appendChild(k)}
  var nm=E("span","num",v);if(u)nm.appendChild(E("small","",u));add(b,E("span","",n),t,nm);if(i==null){b.disabled=true;b.style.cursor="default"}else{b.setAttribute("aria-pressed",String(i===A||i===Bx));b.addEventListener("click",function(){choose(i);var o=ul.querySelectorAll("button");for(var q=0;q<o.length;q++)if(o[q].firstChild.textContent===n)o[q].focus({preventScroll:true})})}
  li.appendChild(b);ul.appendChild(li)}
function choose(i){if(i===A){if(Bx!=null){A=Bx;Bx=null}}else if(i===Bx)Bx=null;else if(Bx==null)Bx=i;else Bx=i;board();duel()}
function duel(){wipe(du);du.appendChild(E("h3","","正面對決"));var a=IME[A],b=Bx==null?null:IME[Bx];
  var w=E("div","aa-who");[[a,"--aa-hl"],[b,"--aa-cmp"]].forEach(function(p){if(!p[0])return;var s=E("span"),k=E("i");k.style.background="var("+p[1]+")";add(s,k,document.createTextNode(p[0][0]));w.appendChild(s)});du.appendChild(w);
  if(!b){du.appendChild(E("p","sub","請從排行榜點選第二套輸入法開始對決。"));return}
  var win=[0,0,0];SETS.forEach(function(_,i){var k=a[1][i]-b[1][i];win[k>0?0:k<0?2:1]++});du.appendChild(E("p","aa-sum","五份公開集合總計："+sp(a[0])+"領先 "+win[0]+" 份，平手 "+win[1]+" 份，"+sp(b[0])+"領先 "+win[2]+" 份。"));
  var d=E("div","aa-duel");SETS.forEach(function(s,i){var x=E("div","d"),p=E("p"),k=a[1][i]-b[1][i];add(p,E("b","",s[0]),E("em","",k?(k>0?a[0]:b[0])+" 多對 "+Math.abs(k)+" 句":"一樣"));x.appendChild(p);
    [[a,"a"],[b,"b"]].forEach(function(z){var r=E("div",z[1]),bar=E("i");bar.style.width=z[0][1][i]/s[1]*100+"%";add(r,bar,E("span","",pct(z[0][1][i],s[1])));x.appendChild(r)});d.appendChild(x)});du.appendChild(d)}
board();duel();

/* ── 逐列勝出矩陣 ── 每列勝出的格子上色（記憶體是最低的勝出），只有一家有數字的列不標勝出。類名照 Project Key 評測協定 */
function pair5(vs,n){return vs.map(function(x){return x==null?null:[x,n]})}
function NR(a){return a.map(function(x){return{t:x[0],s:x[1],v:pair5(x.slice(2),300)}})}
var MX={
 pk:{c:["善解 "+PKV].concat(PKN),low:"越低越好",g:[
  ["總體指標",[{t:"全部 19 類",s:"不給前文，5,700 句",v:pair5(PK5[0],5700)},{t:"全部 19 類",s:"帶前文，5,700 句",v:pair5(PK5[3],5700)},{t:"真實 4 類平均",s:"1,200 句",v:pair5(PK5[1],1200)},{t:"生成 15 類平均",s:"4,500 句",v:pair5(PK5[2],4500)},{t:"記憶體 RSS",s:"MiB，越低越好",v:[PKM[0],152.9,null,null,null],low:1},{t:"記憶體 footprint",s:"MiB，越低越好",v:[PKM[1],71.2,null,null,null],low:1}]],
  ["真實 4 類",NR([["新聞公告","300 句，書面",278,248,269,209,163],["醫療衛教","300 句，書面",288,270,280,244,180],["正式口說","300 句，書面",283,264,279,239,201],["百科知識","300 句，書面",245,223,217,177,114]])],
  ["生成 15 類",NR([["法律","300 句，書面",261,198,241,151,105],["學術","300 句，書面",267,244,260,222,176],["財經商業","300 句，書面",284,269,272,223,150],["科技技術","300 句，書面",284,271,272,226,164],["教育","300 句，書面",278,263,277,235,190],["影音字幕","300 句，書面",288,278,279,250,188],["日常口語","300 句，聊天",287,274,276,258,189],["論壇社群","300 句，聊天",281,276,270,261,170],["向 AI 提問","300 句，聊天",286,279,279,256,196],["評論心得","300 句，聊天",280,267,268,244,182],["客服與工作訊息","300 句，聊天",282,274,282,256,168],["文學散文","300 句，書面",241,228,226,209,159],["歌詞與詩","300 句，書面",275,246,260,230,192],["法規公文","300 句，書面",277,231,269,160,125],["地理旅遊","300 句，書面",290,258,277,222,167]])]]},
 own:{x:[0,8,9,6,2,5,4,3]}};
(function(){var o=MX.own,I=o.x.map(function(i){return IME[i]}),row=function(k){return{t:SETS[k][0],s:SETS[k][1].toLocaleString("en-US")+" 句",v:I.map(function(q){return[q[1][k],SETS[k][1]]})}},sum=function(a){return a.reduce(function(x,y){return x+y},0)},N=sum(SETS.map(function(q){return q[1]}));
  o.c=I.map(function(q){return q[0]});o.g=[["總體指標",[{t:"五份合計",s:N.toLocaleString("en-US")+" 句",v:I.map(function(q){return[sum(q[1]),N]})}]],["公開集合",[row(0),row(1),row(2)]],["分類難題",[row(3),row(4)]]]})();
var mk="own",mw=E("div","mx-w"),mn=E("p","aa-sum"),mf=E("p","sub mx-f");mw.tabIndex=0;mw.setAttribute("role","region");mw.setAttribute("aria-label","分類矩陣表，可以左右捲動");mn.setAttribute("aria-live","polite");
var mh=E("p","sub mx-hint","左右滑動，看其他輸入法。");function hint(){mh.hidden=mw.scrollWidth<=mw.clientWidth+1}window.addEventListener("resize",hint);
function matrix(){var M=MX[mk],t=E("table","mx n"+M.c.length),h=E("thead"),q=E("tr"),wins=M.c.map(function(){return 0}),n=0,tie=0;wipe(mw);
  var a=E("th","mx-g","分群"),b=E("th","mx-i","項目");a.scope=b.scope="col";add(q,a,b);M.c.forEach(function(x,i){var c=E("th",i?"":"mx-h",x);c.scope="col";q.appendChild(c)});h.appendChild(q);t.appendChild(h);
  M.g.forEach(function(g,gi){var B=E("tbody"),gh=E("tr","mx-gr"),gc=E("th","",g[0]);gc.scope="rowgroup";add(gh,gc);M.c.forEach(function(_,i){var z=E("td",i?"":"mx-h");z.setAttribute("aria-hidden","true");gh.appendChild(z)});B.appendChild(gh);
    g[1].forEach(function(R,ri){var tr=E("tr"),it=E("th","mx-i");it.scope="row";add(it,E("span","",R.t),E("small","",R.s));
      if(!ri){var gg=E("th","mx-g",g[0]);gg.scope="rowgroup";gg.rowSpan=g[1].length;tr.appendChild(gg)}tr.appendChild(it);
      var txt=R.v&&R.v.map(function(x){return x==null?null:Array.isArray(x)?pct(x[0],x[1]):x.toFixed(1)+(R.low?"":"%")}),val=txt&&R.v.map(function(x){return Array.isArray(x)?x[0]/x[1]:x}),best=val&&(R.low?Math.min:Math.max).apply(0,val.filter(function(x){return x!=null}));var duo=val&&val.filter(function(x){return x!=null}).length>1;if(duo){n++;if(val.filter(function(x){return x===best}).length>1)tie++}
      M.c.forEach(function(_,i){var v=val?val[i]:null,w=duo&&v!=null&&v===best,c=E("td",(i?"":"mx-h")+(w?(i?" mx-o":" mx-w1"):""),v==null?"—":txt[i]);if(w){wins[i]++;c.appendChild(E("span","mx-sr","，這一列勝出"))}if(v==null)c.appendChild(E("span","mx-sr",mk==="pk"?"補測中":"沒有量"));tr.appendChild(c)});B.appendChild(tr)});t.appendChild(B)});mw.appendChild(t);mw.scrollLeft=0;hint();
  mn.textContent=n?"共 "+n+" 列，"+M.c.map(function(x,i){return wins[i]?sp(x)+"在 "+wins[i]+" 列勝出":""}).filter(Boolean).join("，")+(tie?"，其中 "+tie+" 列並列":"")+"。":"善解 "+PKV+" 的 25 列都量完了；其餘 4 家同機實打補測中，補完前不標勝出。";
  wipe(mf);if(mk==="pk"){var lk=E("a","","「怎麼選字」頁");lk.href="/how#long-run";add(mf,document.createTextNode("Project Key 公開第三批 19 類各 300 句，採預設計分規則；除「帶前文」一列外皆不給前文。善解 v1.4.0 與 v1.3.2 為本機 macOS 26.6.2 虛擬機真 App 實打（fair-eval 63b25fed）；Project Key v0.21.5、蘋果注音 macOS 27 與唯音 5.2.3 原廠辭典取自 Project Key 公開報告（d892935c）逐句輸出並以同規則重算（兩邊機器與系統不同，其餘三家同機記憶體補測中）。記憶體是單一程序連打 10,370 句的峰值，不可與 5 句量法相比。完整條件見"),lk,document.createTextNode("。"))}
  else mf.textContent="不給前文，錯一字整句不算，數字和下方排行榜相同。唯音 5.2.3＋善解模型載入的是善解 v1.3.2 的會意模型。錯字回報收的是善解早期使用者回報的錯字，對善解有利。沒列出的 4 組沒有在任何一列勝出。"}
add(P0,E("h3","","各類分數攤開看"),E("p","sub","每一列勝出的格子會上色：善解勝出是紅底，其他輸入法勝出是灰底。沒測的寫「—」。"),
  add(E("div","aa-bar"),group("資料",[{k:"own",t:"現行五份公開集（"+IME[0][0].slice(3)+"）"},{k:"pk",t:"Project Key 19 類（善解 "+PKV+"）"}],"own",function(k){mk=k;matrix()})),mn,mh,mw,mf);matrix();

/* ── 三平台 ── 記憶體取自 site/how.html 三張公開表的第一趟；延遲取自 LATENCY（各平台量法與硬體不同，見 TN 與小字標註） */
var P3=E("div","aa-panel"),TP=[];MEMORY.forEach(function(m){[[m.a,"記憶體優先","a"],[m.b,"速度優先","b"]].forEach(function(k){if(k[0])TP.push([m.n+"，"+k[1],[+k[0][0][0],+k[0][2][0]].concat(LATENCY[m.n+k[2]]||[null,null]),k[2],m.n])})});
var tm=0,tf="all",tl=E("ol","aa-list"),tn=E("p","sub");
var TN=["單位 MiB。macOS 是 "+MAC.v+" 真 App 的 RSS 尖峰，Windows 是 "+WIN.v+" 背景程式打完字的工作集，Linux 是 "+LNX.v+" 引擎的 RSS 中位數。Linux 沒有速度優先開關。","單位 MiB。macOS 與 Windows 是停手第 100 秒量的，Linux 取停手 100 秒中最後 30 秒的中位數。量的項目與版本和「打字中記憶體」相同。Linux 沒有速度優先開關。","單位毫秒（"+MAC.v+"；各平台硬體與量法不同，不可跨平台直接比對）。macOS 為 Apple M6 純引擎重播開發集 302 句每鍵 p95；Windows 為 Win11 VM 記憶體優先計時版按下到組字出現 p50（首趟 1.26 ms，另見「怎麼選字」頁含候選窗繪製）；Linux 為 Ubuntu VM IBus 引擎每鍵來回 p50（首趟 1.55 ms）。","單位毫秒（"+MAC.v+"；各平台硬體與量法不同，不可跨平台直接比對）。macOS 為 Apple M6 重排開發集 302 句每句 p50；Linux 為 Ubuntu VM IBus 引擎會意重排 p50（首趟 15.2 ms）；macOS 速度優先與 Windows 未單獨量測。"];
function tri(){wipe(tl);var R=TP.filter(function(x){return tf==="all"||x[3]===tf}),mx=Math.max.apply(0,R.map(function(x){return x[1][tm]||0}))||1;
  R.forEach(function(x){var v=x[1][tm],li=E("li",""),b=E("div","aa-row "+(v==null?"":x[2])),t=E("span","tk"+(v==null?" wait":""));if(v!=null){var i=E("i");i.style.width=v/mx*100+"%";t.appendChild(i)}var nm=E("span","num",v==null?(x[3]==="Windows"&&x[2]==="b"&&tm===2?"干擾未列":"未量"):v.toFixed(tm===2?2:1));if(v!=null&&tm>=2){var tg=(LATENCY_TAG[x[3]]||[])[tm-2];if(tg)nm.appendChild(E("small","",tg))}add(b,E("span","",x[0]),t,nm);li.appendChild(b);tl.appendChild(li)});tn.textContent=TN[tm]}
add(P3,E("h3","","三平台的記憶體與延遲"),E("p","sub","同一個核心在 macOS、Windows、Linux 上的用量。同一平台的兩種模式可以直接比。"),
  add(E("div","aa-bar"),group("指標",["打字中記憶體","停手後記憶體","每鍵延遲","語意重排延遲"].map(function(x,i){return{k:i,t:x}}),0,function(k){tm=k;tri()}),group("平台",[{k:"all",t:"全部"},{k:"macOS",t:"macOS"},{k:"Windows",t:"Windows"},{k:"Linux",t:"Linux"}],"all",function(k){tf=k;tri()})),
  add(E("div","aa-leg"),add(E("span"),dot("--aa-hl"),document.createTextNode("記憶體優先")),add(E("span"),dot("--aa-cmp"),document.createTextNode("速度優先"))),tl,tn);
function dot(c){var i=E("i");i.style.background="var("+c+")";return i}
host.appendChild(P3);tri();

/* ── 來源標示 ── */
function dl(rows){var d=E("dl");rows.forEach(function(r){d.appendChild(E("dt","",r[0]));var v=E("dd");v.appendChild(document.createTextNode(r[1]));d.appendChild(v)});return d}
var sr=E("div","aa-src");
add(sr,add(E("div"),add(E("h4","","現行公開實測來源"),E("span","aa-tag","已公開實測")),dl([["散點圖","套件 v2，開發集 302 句與回報錯字 80 句（2026-10-13 至 12-28）"],["排行榜與對決","五份公開集合共 1,210 列（去重 815 題）；其他 10 組於 2026-12-06 至 12-26 虛擬機逐鍵實打"],["記憶體","macOS "+MAC.v+" 真 App（"+MAC.d+"）；Windows "+WIN.v+"（"+WIN.d+"）；Linux "+LNX.v+"（"+LNX.d+"）"],["受測版本","善解 v1.4.0（commit 2fbdabff）"],["公開出處","基準測試頁與「怎麼選字」頁"]])),
  add(E("div"),add(E("h4","","Project Key 5,700 句"),E("span","aa-tag","已收錄 5 組")),dl([["善解實打","善解 "+PKV+"（2fbdabff）與 v1.3.2（cd5f349d），全新 macOS 26.6.2 虛擬機真 App 實打"],["對照來源","Project Key v0.21.5、蘋果注音 macOS 27、唯音 5.2.3 取自 Project Key 公開報告（d892935c）逐句輸出，同規則重算"],["評測程式","Project Key fair-eval（63b25fed）預設計分規則"],["題目","公開第三批，19 類各 300 句"],["記憶體補測","善解 v1.4.0／v1.3.2 已有長跑峰值；其餘三家同機記憶體補測中"]])));
host.appendChild(sr);

/* ── 條件說明 ── */
var cd=E("details","aa-cond"),sm=E("summary","","測試條件、各輸入法量法與我方實測新發現"),ch=G("svg",{viewBox:"0 0 18 18","aria-hidden":"true"});ch.appendChild(G("path",{d:"M3 6l6 6 6-6",fill:"none",stroke:"currentColor","stroke-width":2,"stroke-linecap":"round","stroke-linejoin":"round"}));sm.appendChild(ch);cd.appendChild(sm);
var inn=E("div","in");function sec(h,ps,ul){var d=E("div"),b=E("div");d.appendChild(E("h4","",h));if(ul){var u=E("ul");ps.forEach(function(p){u.appendChild(E("li","",p))});b.appendChild(u)}else ps.forEach(function(p){b.appendChild(E("p","",p))});d.appendChild(b);inn.appendChild(d);return b}
sec("資料隔離與學習狀態",["每套輸入法在開打前皆關閉學習功能或清除記憶檔，每句從空白文件起打；跑完後重打前 20 句核對輸出一致性。"]);
sec("前文與寬鬆對照判分",["排行榜五份集合皆不帶前文，採統一寬鬆對照（單字異體對照「她妳它牠嘗周臺裏 → 他你他他嚐週台裡」與教育部異體詞表）。","散點圖之善解各版依出貨設定執行並讀取評測集寫好的前文；Project Key 5,700 句另列「帶前文」一項。"]);
sec("實機與評測引擎核對",["善解兩組為 v1.4.0 評測程式輸出（已於 v1.0.0 與虛擬機實打核對 dev302 前 20 句 20／20 逐句相同）；其餘 10 組全數在 macOS 26.6.2 虛擬機逐鍵實打。"]);
sec("記憶體量測方式",["散點圖採用 macOS 真 App 打字中尖峰 phys_footprint（活動監視器「記憶體」欄，預設記憶體優先，收錄 v1.2.2 起同條件實測版本）；更早版本之套件 v2 重播峰值 RSS 仍列於展開明細表。","完整 App 記憶體列於排行榜「記憶體 RSS」「記憶體 footprint」與下方「平裝，還是精裝」區；5,700 句跨輸入法對照同時列 RSS 與 phys_footprint，並加總多程序峰值。","三平台各用系統自己的算法：macOS 量真 App 的 RSS 與 phys_footprint，Windows 量背景程式的工作集與私有提交量，Linux 量引擎程序的 RSS。每個平台都打 5 句聊天句。停手後，macOS 與 Windows 在第 100 秒再量一次，Linux 取 100 秒中最後 30 秒的中位數。"]);
sec("各輸入法量測條件",["善解 v1.4.0：聊天出貨設定評測程式；關閉語意校正組則不載入會意模型，僅以 n-gram 與詞庫解碼。", "蘋果注音：macOS 26.6.2 內建注音，出廠預設並關閉「調整字詞頻率」，虛擬機文字編輯實打，結尾重打前 20 句相同。", "晶晶 3.4：出廠預設（含重排引擎），開打前清除記憶檔並關閉學習；公開三集結尾重打前 20 句相同，hard-1 單機重跑並拉長送出前等待（結尾重打 20 句中有 2 句因非同步重排逾時而異）。", "自然 13.2.1：出廠預設並關閉學習，虛擬機文字編輯實打，結尾重打前 20 句相同。", "唯音 5.2.3：個人用 zip 版、出廠預設與內建辭典，漸退記憶模組關閉並清檔，於測試程式文字視窗逐鍵實打（三份公開集與 hard-1 聊天共 865 句與文字編輯實打逐句相同）。", "唯音 5.2.3／5.1.4 搭善解辭典：裝入由善解詞庫與模型轉出之 vchewing-dict-2，五份集合 1,210 句兩版結果逐句相同。", "唯音 5.2.3 搭善解模型（兩組）：透過唯音 DOTF 載入善解 v1.3.2 會意模型（weight 1、tau 0、margin 0、候選 16 個），停手 4.2 秒後送出；單次重排逾 2 秒時唯音保留重排前結果（兩組共 2,420 句中 14 句）。", "唯音 5.1.4：十二月初量測之對照版本，漸退記憶關閉並清檔，文字編輯實打。", "小麥 3.1.1：出廠預設，開打前清除支援目錄並重啟，結尾重打前 20 句逐句相同。"],true);
sec("5,700 句新增標註欄位",["Project Key 僅收錄正式 release 版實測，並完整標明 release 版本號、評測程式分支、版本與 commit SHA。","逐家標明組字長度上限、重排逾時處置方式，以及成績為開發者自測或我方複測。"]);
var fb=sec("我方實測新發現",["已公開實測："+MAC.v+" 開啟「速度優先」時打字中 RSS 為 "+both(MAC.b[0])+" MiB，「記憶體優先」為 "+both(MAC.a[0])+" MiB，兩者選字結果相同。Windows "+WIN.v+" 工作集分別為 "+both(WIN.b[0])+" 與 "+both(WIN.a[0])+" MiB。Linux "+LNX.v+" 一律記憶體優先，引擎 RSS 為 "+both(LNX.a[0])+" MiB。"]);
fb.appendChild(E("p","","Project Key 5,700 句（真 App 實打）：不給前文，善解 v1.3.2 答對 4,861 句，"+PKV+" 答對 "+PK[0][1].toLocaleString("en-US")+" 句。"));
cd.appendChild(inn);host.appendChild(cd);
})();
})();
