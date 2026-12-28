// The test's stand-in for Relay's old Node.js runtime: `relayw` keeps `serve` alive, `serve` answers and can be told to restart.
const { spawn } = require('child_process'), http = require('http'), fs = require('fs'), path = require('path');
const root = path.resolve(__dirname, '..', '..');
if (process.argv[2] === 'relayw') {
  const go = () => spawn(process.execPath, [__filename, 'serve'], { stdio: 'ignore', windowsHide: true }).on('exit', c => c === 0 || c === 3 ? process.exit() : setTimeout(go, 2000));
  go();
} else {
  const port = +/port = (\d+)/.exec(fs.readFileSync(path.join(root, 'relay.toml'), 'utf8'))[1];
  http.createServer((q, r) => {
    r.setHeader('content-type', 'application/json');
    if (q.url === '/health') return r.end('{"name":"relay"}');
    r.end('{"restarted":true}'); setTimeout(() => process.exit(75), 300);
  }).listen(port, '127.0.0.1');
}
