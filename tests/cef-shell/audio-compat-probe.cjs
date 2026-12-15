'use strict';
// Read-only audio/speech compatibility probe. It lists device and language metadata only:
// it never opens a microphone, records, or plays sound, and reads no user profile.
const { execFileSync } = require('node:child_process');

const script = [
  "$ErrorActionPreference='SilentlyContinue'",
  "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)",
  "$os=(Get-CimInstance Win32_OperatingSystem)",
  "$ep=@(Get-PnpDevice -PresentOnly -Class AudioEndpoint | Select-Object Status,FriendlyName,InstanceId)",
  "$langs=@((Get-WinUserLanguageList).LanguageTag)",
  "[pscustomobject]@{os=$os.Caption;build=$os.BuildNumber;langs=$langs;endpoints=$ep}|ConvertTo-Json -Depth 4 -Compress",
].join(';');
const out = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { encoding: 'utf8', timeout: 30000 });
const info = JSON.parse(out);
const endpoints = [].concat(info.endpoints || []);
function devices(flow) {
  return endpoints.filter(d => d.InstanceId?.includes('{0.0.' + flow + '.'))
    .map(d => ({ name: d.FriendlyName, status: d.Status }));
}
console.log(JSON.stringify({
  os: info.os, build: info.build, languages: info.langs,
  audioEndpoints: endpoints.length, capture: devices(1), playback: devices(0),
  note: 'Metadata only. A real capture and audibility need a person at the device.',
}, null, 2));
