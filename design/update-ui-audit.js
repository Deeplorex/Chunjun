// UI/visual/functional audit & AIGC read-only sync for Chunjun Figma file A1vGeie8es1ZWYTU8dJnIQ.
// Status: prepared, NOT yet executed because the connected Figma account (Codingendless / View seat)
// lacks access to file A1vGeie8es1ZWYTU8dJnIQ. Run this in the Figma Plugin API console on page 5:5.
// Follows figma-use rules: async page switch, dynamic font loading, type narrowing, returns affected IDs.

const page = await figma.getNodeByIdAsync('5:5');
if (!page || page.type !== 'PAGE') {
  return { error: 'Page 5:5 not found' };
}
await figma.setCurrentPageAsync(page);

// Collect and load every font used on page 5:5 before any text mutation.
const fonts = new Map();
for (const textNode of page.findAllWithCriteria({ types: ['TEXT'] })) {
  for (const seg of textNode.getStyledTextSegments(['fontName'])) {
    fonts.set(JSON.stringify(seg.fontName), seg.fontName);
  }
}
await Promise.all([...fonts.values()].map((font) => figma.loadFontAsync(font)));

const mutatedNodeIds = new Set();
const removedNodeIds = [];
const missing = [];

function removeNode(node) {
  if (!node || node.removed) return;
  if (node.parent) mutatedNodeIds.add(node.parent.id);
  removedNodeIds.push(node.id);
  if ('findAll' in node) {
    for (const child of node.findAll(() => true)) {
      removedNodeIds.push(child.id);
    }
  }
  node.remove();
}

function replaceText(node, nextText) {
  if (!node || node.type !== 'TEXT' || node.removed) return;
  if (node.characters === nextText) return;
  node.characters = nextText;
  node.name = nextText.slice(0, 80);
  mutatedNodeIds.add(node.id);
}

// 1. Exact/substring removals across all screens on page 5:5.
const removePatterns = [
  /保留色彩配置（未接入）/u,
  /全部已选 · 共 \d+ 张可处理/u,
  /用途水印会直接画进导出图片/u,
  /源文件保持只读，只导出处理后的副本。/u,
  /重新选择源文件后可继续/u,
  /调整设置并重试/u,
  /按 EXIF 方向自动旋正/u,
  /保持原样（未接入）/u,
  /从列表移除/u,
  /不会静默丢帧或只留首页。/u,
];

for (const screen of page.children.filter((n) => n.type === 'FRAME' && n.width >= 1120)) {
  for (const textNode of screen.findAllWithCriteria({ types: ['TEXT'] })) {
    if (textNode.removed) continue;
    if (removePatterns.some((pattern) => pattern.test(textNode.characters))) {
      // If inside a checkbox/note/button container directly owned by inspector/panel, remove the container.
      const parent = textNode.parent;
      if (
        parent &&
        (parent.name === 'Note' ||
          /保留色彩配置|按 EXIF 方向|从列表移除|调整设置并重试/.test(parent.name))
      ) {
        removeNode(parent);
      } else {
        removeNode(textNode);
      }
    }
  }
}

// 2. Targeted copy tightening replacements matching src/App.tsx and src/components/ExportOptions.tsx.
const textReplacements = [
  {
    find: '。源文件保持只读。',
    replace: '',
    label: '移除底部重复的源文件保持只读提示',
  },
  {
    find: '未达标不会记成成功。',
    replace: '',
    label: '移除重复的未达标说明',
  },
  {
    find: 'PNG 转为 8 位调色板（有损，明显变小）',
    replace: 'PNG 转为 8 位调色板（有损）',
    label: '精简 PNG 调色板开关文案',
  },
  {
    find: 'WebP / AVIF 副本不承载 EXIF / ICC / XMP，导出前会请求确认。',
    replace: 'WebP / AVIF 不保留 EXIF / ICC / XMP。',
    label: '精简 WebP / AVIF 元数据提示',
  },
  {
    find: 'ICC 与 EXIF 随 JPEG/PNG 副本自动迁移复检；EXIF 方向烘焙为正向像素。WebP / AVIF 目标不承载这些字段，导出前会请求确认。',
    replace: '不保留 EXIF / ICC / XMP。',
    label: '精简转换面板常驻说明（仅 WebP/AVIF 显示）',
  },
  {
    find: '只写入你自己的作者、版权与说明，不添加、不修改任何 AIGC 声明。至少填写一项；切回“检测”则本次不写入。',
    replace: '仅写入作者、版权与说明，不添加、不修改任何 AIGC 声明。',
    label: '精简个人声明说明',
  },
  {
    find: '暂停将在当前文件完成后生效。取消会保留已经完成的副本。',
    replace: '取消不会删除已完成副本。',
    label: '精简进度页提示',
  },
  {
    find: '已暂停：当前文件完成后停住。',
    replace: '已暂停，当前文件完成后停住。',
    label: '精简暂停提示',
  },
  {
    find: '保留原文件（不改字节）',
    replace: '保留原文件',
    label: '精简动画保留选项',
  },
  {
    find: '只导出第 1 帧',
    replace: '提取指定帧（页）',
    label: '更新为支持指定帧/页选择器',
  },
  {
    find: '导出当前图片',
    replace: '导出全部就绪图片',
    label: '明水印导出主按钮与批量行为一致',
  },
  {
    find: '用途水印已设置 · 仅作用于导出副本',
    replace: '明水印已启用',
    label: '精简明水印底栏摘要',
  },
  {
    find: '尚未设置用途水印',
    replace: '未启用明水印',
    label: '精简明水印空状态摘要',
  },
  {
    find: '补充 / 改写声明',
    replace: '添加作者与版权',
    label: '同步 2026-12-09 移除 AIGC 改写后的按钮文案',
  },
  {
    find: '补充 / 改写',
    replace: '作者与版权',
    label: '同步 2026-12-09 元数据两态分段文案',
  },
  {
    find: '色彩配置',
    replace: '容器字段',
    label: '证据表色彩配置行改为容器字段',
  },
];

for (const item of textReplacements) {
  const hits = page
    .findAllWithCriteria({ types: ['TEXT'] })
    .filter((node) => !node.removed && node.characters.includes(item.find));
  if (hits.length === 0) {
    missing.push(item.label);
    continue;
  }
  for (const node of hits) {
    replaceText(node, node.characters.split(item.find).join(item.replace).trim());
  }
}

// 3. Sync 2026-12-09 AIGC read-only decision on key screens.
// 3a. Detection screen (11:732): remove delete metadata button & old 3-tab "删除" option.
const detectScreen = await figma.getNodeByIdAsync('11:732');
if (detectScreen && detectScreen.type === 'FRAME') {
  for (const node of detectScreen.findAllWithCriteria({ types: ['TEXT'] })) {
    if (node.removed) continue;
    if (node.characters.trim() === '删除元数据声明') {
      removeNode(node.parent && node.parent.type === 'INSTANCE' ? node.parent : node);
    } else if (node.characters.trim() === '删除') {
      removeNode(node.parent && node.parent.name.includes('Tab') ? node.parent : node);
    }
  }
  mutatedNodeIds.add(detectScreen.id);
} else {
  missing.push('画板 11:732（水印与声明 · 检测）');
}

// 3b. Old metadata add/rewrite screen (25:121): rename to personal author & copyright declaration, remove vendor/AIGC label controls.
const metaSignScreen = await figma.getNodeByIdAsync('25:121');
if (metaSignScreen && metaSignScreen.type === 'FRAME') {
  metaSignScreen.name = '13 / 水印与声明 · 作者与版权';
  mutatedNodeIds.add(metaSignScreen.id);
  const vendorPatterns = /^(来源平台|声明主体|生成属性|内容编号|ContentProducer|ProduceID|ReservedCode)/u;
  for (const textNode of metaSignScreen.findAllWithCriteria({ types: ['TEXT'] })) {
    if (textNode.removed) continue;
    if (textNode.characters.includes('元数据添加与改写')) {
      replaceText(textNode, '作者与版权声明');
    } else if (vendorPatterns.test(textNode.characters.trim())) {
      removeNode(
        textNode.parent && textNode.parent.name.startsWith('Field')
          ? textNode.parent
          : textNode,
      );
    }
  }
} else {
  missing.push('画板 25:121（水印与声明 · 作者与版权）');
}

// 3c. Old metadata deletion screen (25:313): mark as archived/deprecated (do not delete history silently).
const metaDeleteScreen = await figma.getNodeByIdAsync('25:313');
if (metaDeleteScreen && metaDeleteScreen.type === 'FRAME') {
  metaDeleteScreen.name = '14 / [已废弃 · 2026-12-09] 原元数据删除';
  metaDeleteScreen.opacity = 0.5;
  mutatedNodeIds.add(metaDeleteScreen.id);
} else {
  missing.push('画板 25:313（原元数据删除）');
}

// 4. Progress screen (11:1352): align bottom action bar buttons to live pause/cancel controls.
const progressScreen = await figma.getNodeByIdAsync('11:1352');
if (progressScreen && progressScreen.type === 'FRAME') {
  const bar = progressScreen.children.find((n) => n.name === 'Persistent action bar');
  if (bar && 'findAllWithCriteria' in bar) {
    for (const t of bar.findAllWithCriteria({ types: ['TEXT'] })) {
      if (t.characters.trim() === '更改保存位置') replaceText(t, '取消剩余项');
      if (t.characters.trim() === '查看处理记录') replaceText(t, '暂停处理');
    }
    mutatedNodeIds.add(bar.id);
  }
  mutatedNodeIds.add(progressScreen.id);
} else {
  missing.push('画板 11:1352（正在处理）');
}

return {
  fileKey: 'A1vGeie8es1ZWYTU8dJnIQ',
  pageId: '5:5',
  mutatedNodeIds: [...mutatedNodeIds],
  removedNodeIds: [...new Set(removedNodeIds)],
  missing,
};
