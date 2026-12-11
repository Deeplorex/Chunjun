const fs=require('fs');
const p=JSON.parse(fs.readFileSync('design/product-scope.json','utf8'));
if(!p.screens.some(s=>s.startsWith('12 ')))p.screens.push('12 压缩／目标体积未达标');
fs.writeFileSync('design/product-scope.json',JSON.stringify(p,null,2)+'\n');
const gen=fs.readFileSync('design/make-scope.cjs','utf8').replace('12 个关键画面','${p.screens.length} 个关键画面');
fs.writeFileSync('design/make-scope.cjs',gen);
require('./make-scope.cjs');
const f=JSON.parse(fs.readFileSync('design/figma-state.json','utf8'));
const names=['开始处理','压缩工作区','格式转换','裁剪工作区','标识检测','标识删除','标识改写','导出检查','处理进度','完成与重试','设置','标识报告','目标体积未达标','元数据声明','元数据删除','用途明水印'];
// 2026-12-09 起 AIGC 声明只读取和保留（不添加、不改写、不删除），个人声明保留。
// “元数据声明”“元数据删除”两帧是 2026-11-02 的设计稿，Figma 画面尚未同步，这里标明以免当成现行设计。
const captions=['空白导入与拖放入口','批量设置、滑杆对比与节省体积','目标格式、透明背景与色彩','精确裁剪比例与输出尺寸','分层证据与人工复核','像素修补与文件字段分开处理','可见文字改写与文件来源编辑','副本、目录、重名与来源信息检查','实际进度、暂停与取消反馈','部分失败与重新选择源文件','本地组件、缓存和任务性能','来源字段变更与检测能力说明','质量下限与目标体积的恢复路径','2026-11-02 设计稿：自动识别来源平台与一键处理；2026-12-09 起只保留检测与作者与版权，画面待同步','2026-11-02 设计稿；2026-12-09 起删除声明功能已按合规决定移除，仅作历史资料','证件复印件用途标注与斜向平铺'];
const features=p.modules.reduce((s,m)=>s+m.features.length,0);
fs.writeFileSync('design/index.html',`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>纯钧 · 设计交付</title><style>*{box-sizing:border-box}body{margin:0;background:#f7f7f3;color:#252e29;font:14px/1.8 "Microsoft YaHei",sans-serif}main{max-width:1440px;margin:40px auto;padding:0 32px}h1{font-size:36px;margin-bottom:4px}p{color:#68746b}nav{display:flex;gap:24px;padding:22px 0 32px}a{color:#276650}article{margin-bottom:36px;background:white;padding:24px}article h2{font-size:18px;margin:0}article p{margin:4px 0 12px}img{width:100%;height:auto;display:block}.grid{display:grid;grid-template-columns:1fr 1fr;gap:24px}footer{padding:24px;color:#68746b}@media(max-width:950px){.grid{display:block}main{padding:0 16px}nav{flex-wrap:wrap}}</style><main><header><p>神兵系列 / 图片处理 / 2026-11-02</p><h1>纯钧 · 产品与高保真设计</h1><p>${features} 项功能 · 16 个设计预览 · 可编辑 Figma 图层与主要流程跳转。2026-12-09 起元数据声明只做检测与个人声明，下方“元数据声明”“元数据删除”两帧为当时的设计稿。</p><p>风格：暖白、石墨、青绿，简洁的专业桌面工具。当前交付为产品定义与设计演示，图中数据为示例。</p><nav><a href="https://www.figma.com/design/${f.fileKey}?node-id=11-105">打开 Figma 高保真</a><a href="https://www.figma.com/proto/${f.fileKey}?node-id=11-28&starting-point-node-id=11%3A28">体验主要流程</a><a href="纯钧-完整功能清单.html">完整功能清单</a><a href="../assets/brand/index.html">Logo 与图标资产</a><a href="https://www.figma.com/design/${f.fileKey}?node-id=13-5">产品定义与设计方向</a></nav></header><div class="grid">${names.map((name,i)=>`<article><h2>${String(i).padStart(2,'0')} · ${name}</h2><p>${captions[i]}</p><a href="https://www.figma.com/design/${f.fileKey}?node-id=${f.screens[i].id.replace(':','-')}"><img src="${name}.png" alt="纯钧${name}高保真界面" loading="lazy"></a></article>`).join('')}</div><footer>标识分为明水印与元数据声明。用途、版权、品牌和 AIGC 均可作为用途；元数据读取与个人声明写入无需 AI 模型，AIGC 声明只读取和保留。完整能力边界与来源见功能清单。</footer></main></html>`);
const missing=names.filter(n=>!fs.existsSync('design/'+n+'.png'));
console.log(JSON.stringify({features:p.modules.reduce((s,m)=>s+m.features.length,0),screens:p.screens.length,previews:names.length,missing}));
