const fs = require('node:fs');
const path = require('node:path');
const root = path.resolve(__dirname, '..');
const destination = path.join(root, 'dist');
fs.mkdirSync(destination, { recursive: true });
fs.copyFileSync(path.join(root, 'prototype.html'), path.join(destination, 'index.html'));
fs.copyFileSync(path.join(root, 'workspace-store.js'), path.join(destination, 'workspace-store.js'));
fs.copyFileSync(path.join(root, 'workload.js'), path.join(destination, 'workload.js'));
fs.copyFileSync(path.join(root, 'translation-json.js'), path.join(destination, 'translation-json.js'));
fs.copyFileSync(path.join(root, 'excel-export.js'), path.join(destination, 'excel-export.js'));
fs.mkdirSync(path.join(destination, 'vendor'), { recursive: true });
fs.copyFileSync(path.join(root, 'node_modules/exceljs/dist/exceljs.min.js'), path.join(destination, 'vendor/exceljs.min.js'));
fs.copyFileSync(path.join(root, 'node_modules/exceljs/LICENSE'), path.join(destination, 'vendor/exceljs.LICENSE'));
fs.copyFileSync(path.join(root, 'preview-player.js'), path.join(destination, 'preview-player.js'));
fs.copyFileSync(path.join(root, 'app-icon.svg'), path.join(destination, 'app-icon.svg'));
fs.copyFileSync(path.join(root, 'import-worker.js'), path.join(destination, 'import-worker.js'));
fs.copyFileSync(path.join(root, 'LICENSE-UNICODE.txt'), path.join(destination, 'LICENSE-UNICODE.txt'));

for (const file of ['diagnostics.js', 'feedback.js', 'video-library.js', 'tutorial.js', 'tutorial-media.js', 'tutorial.css']) fs.copyFileSync(path.join(root,file),path.join(destination,file));
