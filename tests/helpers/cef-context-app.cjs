'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { execFile } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { promisify } = require('node:util');
const { check, spawnApp, until } = require('./cef-cdp.cjs');

const SOURCE = String.raw`
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

static class ForegroundFixture {
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern bool GetUserObjectInformation(IntPtr desktop, int index, StringBuilder name, int size, out int needed);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);

    [STAThread]
    static int Main(string[] args) {
        var desktop = new StringBuilder(64);
        int needed;
        if (args.Length == 0 ||
            !GetUserObjectInformation(GetThreadDesktop(GetCurrentThreadId()), 2, desktop, desktop.Capacity * 2, out needed) ||
            desktop.ToString() != "NaruTest") return 3;

        string marker = Path.Combine(args[0], "foreground.txt");
        string stop = Path.Combine(args[0], "close.txt");
        using (var form = new Form { Text = "Naru synthetic foreground app", Width = 360, Height = 140 })
        using (var poll = new Timer { Interval = 200 }) {
            DateTime started = DateTime.UtcNow;
            bool reachedForeground = false;
            poll.Tick += delegate {
                if (File.Exists(stop) || (DateTime.UtcNow - started).TotalSeconds >= 16) {
                    form.Close();
                    return;
                }
                if (!reachedForeground) {
                    form.Activate();
                    SetForegroundWindow(form.Handle);
                }
                bool foreground = GetForegroundWindow() == form.Handle;
                reachedForeground |= foreground;
                try {
                    string state = foreground ? "foreground" : "inactive";
                    if (!reachedForeground && (DateTime.UtcNow - started).TotalSeconds >= 7)
                        state = "continuously-inactive";
                    File.WriteAllText(marker, state);
                } catch (IOException) {
                    // The report probe can be reading the previous heartbeat.
                }
            };
            form.Shown += delegate { poll.Start(); };
            Application.Run(form);
            return reachedForeground ? 0 : 4;
        }
    }
}
`;

module.exports = async function prepareForegroundApp(fixtureRoot) {
  check(process.platform === 'win32' && process.env.NARU_TEST_VISIBLE !== '1',
    'The synthetic foreground fixture requires the hidden Windows test desktop');
  const csc = path.join(process.env.SystemRoot, 'Microsoft.NET', 'Framework64', 'v4.0.30319', 'csc.exe');
  check(fs.existsSync(csc), 'Windows Framework csc.exe is missing');
  const name = 'naru-activity-smoke-' + randomBytes(6).toString('hex') + '.exe';
  const folder = fs.mkdtempSync(path.join(fixtureRoot, 'activity-app-'));
  const exe = path.join(folder, name);
  const source = path.join(folder, 'foreground.cs');
  const marker = path.join(folder, 'foreground.txt');
  fs.writeFileSync(source, SOURCE, { flag: 'wx' });
  const env = { ...process.env, TEMP: folder, TMP: folder };
  await promisify(execFile)(csc, ['/nologo', '/target:winexe', '/r:System.Windows.Forms.dll', '/out:' + exe, source],
    { cwd: folder, env, windowsHide: true, timeout: 15_000 });

  return {
    name,
    async measure(readCount) {
      const child = spawnApp(exe, [folder], { cwd: folder, env, stdio: 'ignore' });
      let exited;
      child.once('exit', (code, signal) => { exited = { code, signal }; });
      child.once('error', () => { exited = { code: null }; });
      const heartbeat = () => fs.existsSync(marker) && Date.now() - fs.statSync(marker).mtimeMs < 1_000 &&
        fs.readFileSync(marker, 'utf8');
      try {
        const state = await until('Synthetic app reported its Win32 foreground state', () => {
          check(!exited, 'Synthetic foreground app exited with code ' + exited?.code);
          const current = heartbeat();
          return (current === 'foreground' || current === 'continuously-inactive') && current;
        }, 13_000);
        if (state === 'continuously-inactive') {
          const count = await readCount();
          check(count === 0 && heartbeat() === state, 'A background app appeared in the report or changed focus');
          return { foregroundObserved: false, backgroundExcluded: true, count };
        }
        const count = await until('Native report counted the foreground Windows app', async () => {
          check(!exited && heartbeat() === 'foreground', 'Synthetic app lost foreground before its count was verified');
          const value = await readCount();
          return !exited && heartbeat() === 'foreground' && value;
        }, 10_000, 200);
        check(count === 1, 'A single foreground Windows app was counted more than once');
        return { foregroundObserved: true, count };
      } finally {
        if (!exited) {
          try {
            fs.writeFileSync(path.join(folder, 'close.txt'), '', { flag: 'wx' });
            await until('Synthetic foreground app closed', () => exited, 4_000);
          } catch (error) {
            child.kill();
            await until('Synthetic foreground app terminated', () => exited, 4_000);
            throw error;
          }
        }
      }
    },
  };
};
