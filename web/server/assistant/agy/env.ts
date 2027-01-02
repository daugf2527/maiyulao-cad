/**
 * What `agy` gets from the helper's surroundings, and nothing else. A key, a token or a cloud setting of another tool
 * must not reach it. `STAND_IN_` only steers the stand-in of the tests.
 */
const NAMES = new Set([
  'PATH', 'HOME', 'USER', 'LOGNAME', 'SHELL', 'TERM', 'TMPDIR', 'TEMP', 'TMP', 'LANG', 'TZ',
  // Where a sign-in opens its browser, and where Linux keeps the keys.
  'BROWSER', 'DISPLAY', 'WAYLAND_DISPLAY', 'XAUTHORITY', 'DBUS_SESSION_BUS_ADDRESS', '__CF_USER_TEXT_ENCODING',
  // A network that needs a proxy or its own certificates.
  'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY', 'SSL_CERT_FILE', 'SSL_CERT_DIR', 'NODE_EXTRA_CA_CERTS',
  // Windows.
  'SYSTEMROOT', 'SYSTEMDRIVE', 'WINDIR', 'COMSPEC', 'PATHEXT', 'USERPROFILE', 'HOMEDRIVE', 'HOMEPATH', 'APPDATA',
  'LOCALAPPDATA', 'PROGRAMDATA', 'PROGRAMFILES', 'PROGRAMFILES(X86)', 'USERNAME',
])
const PREFIXES = ['LC_', 'XDG_', 'STAND_IN_']

export function cleanAgyEnv(source: NodeJS.ProcessEnv = process.env): Record<string, string> {
  const env: Record<string, string> = {}
  for (const [name, value] of Object.entries(source)) {
    const upper = name.toUpperCase()
    if (value !== undefined && (NAMES.has(upper) || PREFIXES.some((prefix) => upper.startsWith(prefix)))) env[name] = value
  }
  // An answer must not change the person's program, and a new version has not been checked. Homebrew sets this too.
  env.AGY_CLI_DISABLE_AUTO_UPDATE = 'true'
  // Our tools are on this computer, so no proxy may see the way to them.
  if (Object.keys(env).some((name) => /^(?:https?|all)_proxy$/i.test(name))) {
    env.NO_PROXY = env.no_proxy = [env.NO_PROXY ?? env.no_proxy, '127.0.0.1'].filter(Boolean).join(',')
  }
  return env
}
