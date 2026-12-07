// Runs one command in a sandbox through its terminal window, over the
// API's WebSocket as the browser opens it, for scripts/vm-sandboxes-test.sh:
// the command is typed into the tmux session named, followed by a marker
// with its exit status, and what came back until the marker is printed
// (escapes left out). Exits with the command's status, or 99 when the
// marker never came.
//
//   node scripts/vm-sandbox-terminal-probe.mjs <wss url> <cookie> <origin> <csrf token> <command> [seconds]
//
// The URL names the session (`?session=…`) and a wide window, so the
// marker is never wrapped. The VM's certificate is its own: run with
// NODE_TLS_REJECT_UNAUTHORIZED=0.
const [url, cookie, origin, csrf, command, seconds = '120'] = process.argv.slice(2)
if (!url || !cookie || !origin || !csrf || !command) {
  console.error('usage: vm-sandbox-terminal-probe.mjs <wss url> <cookie> <origin> <csrf token> <command> [seconds]')
  process.exit(2)
}

const marker = `ZDLEND${Math.floor(Math.random() * 1e9)}`
const socket = new WebSocket(url, {
  protocols: ['zendiloos', `zendiloos.csrf.${csrf}`],
  headers: { Cookie: cookie, Origin: origin },
})
socket.binaryType = 'arraybuffer'
let seen = ''
const plain = () =>
  seen
    // CSI and OSC sequences, then other escapes and control characters.
    .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\x1b\][^\x07\x1b]*(\x07|\x1b\\)/g, '')
    .replace(/\x1b[()][0-9A-Za-z]|\x1b[=>78DEHMc]/g, '')
    .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, '')
const done = (code) => {
  console.log(plain())
  socket.close()
  process.exit(code)
}
const timer = setTimeout(() => done(99), Number(seconds) * 1000)

socket.addEventListener('open', () => {
  // The shell's prompt first; tmux needs a moment to attach.
  setTimeout(() => {
    socket.send(new TextEncoder().encode(`${command}; echo ${marker}=$?\r`))
  }, 1500)
})
socket.addEventListener('message', (event) => {
  seen += typeof event.data === 'string' ? event.data : new TextDecoder().decode(event.data)
  const found = plain().match(new RegExp(`${marker}=(\\d+)`))
  if (found) {
    clearTimeout(timer)
    done(Number(found[1]))
  }
})
socket.addEventListener('error', () => done(98))
socket.addEventListener('close', () => done(97))
