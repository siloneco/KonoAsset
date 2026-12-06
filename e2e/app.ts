import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import {
  access,
  mkdir,
  mkdtemp,
  open,
  readFile,
  rm,
  writeFile,
} from 'node:fs/promises'
import type { FileHandle } from 'node:fs/promises'
import { createServer } from 'node:net'
import path from 'node:path'
import { setTimeout } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import type { TestContext } from 'node:test'
import { remote } from 'webdriverio'
import type { PreferenceStore } from '../src/lib/bindings.ts'
import { resolveDrivers } from './drivers.ts'

type VersionedPreference = {
  version: 6
  data: PreferenceStore
}

type TauriCapabilities = Parameters<typeof remote>[0]['capabilities'] & {
  'tauri:options': {
    application: string
    webviewOptions?: { userDataFolder: string }
  }
}

const projectRoot = fileURLToPath(new URL('..', import.meta.url))
const executable = process.platform === 'win32' ? 'konoasset.exe' : 'konoasset'
const application = path.join(
  projectRoot,
  'src-backend/target/e2e/debug',
  executable,
)

// Reserve both ports together so the native driver cannot get the proxy port.
async function driverPorts() {
  const servers = [createServer(), createServer()]
  try {
    for (const server of servers) {
      server.listen(0, '127.0.0.1')
      await once(server, 'listening')
    }
    return servers.map((server) => {
      const address = server.address()
      if (!address || typeof address === 'string') {
        throw new Error('WebDriver port was not assigned')
      }
      return address.port
    })
  } finally {
    await Promise.all(
      servers.map(
        (server) =>
          new Promise<void>((resolve) => server.close(() => resolve())),
      ),
    )
  }
}

async function waitForProcessExit(pid: number) {
  const deadline = performance.now() + 10_000
  while (performance.now() < deadline) {
    try {
      process.kill(pid, 0)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ESRCH') return
      throw error
    }
    await setTimeout(50)
  }
  throw new Error(`Process ${pid} did not exit before restarting the app`)
}

/** Start a fresh real application and WebDriver session for each test. */
export async function startApp(
  t: TestContext,
  options: {
    setup?: boolean
    preference?: Partial<PreferenceStore>
    initialData?: (root: string) => Promise<void>
  } = {},
) {
  if (!['win32', 'linux'].includes(process.platform)) {
    throw new Error('tauri-driver E2E supports Windows and Linux only')
  }
  await access(application).catch(() => {
    throw new Error('E2E binary is missing. Run pnpm test:e2e:build first.')
  })
  const { driver: driverPath, nativeDriver } = await resolveDrivers()

  const runsDir = path.join(projectRoot, 'src-backend/target/e2e-runs')
  await mkdir(runsDir, { recursive: true })
  const root = await mkdtemp(path.join(runsDir, 'test-'))
  const preferencePath = path.join(root, 'app/preference.json')
  const resources: {
    browser?: Awaited<ReturnType<typeof remote>>
    driver?: ChildProcess
    driverLog?: FileHandle
  } = {}
  let driverError: Error | undefined
  // Node.js 24 exposes this at runtime, but @types/node does not declare it yet.
  const hasFailed = () => 'error' in t && Boolean(t.error)

  // Register before startup: a failed session must also release its processes.
  t.after(async () => {
    const { browser, driver, driverLog } = resources
    try {
      if (hasFailed() && browser) {
        await browser
          .getPageSource()
          .then((html) => writeFile(path.join(root, 'failure.html'), html))
          .catch(() => {})
        await browser
          .saveScreenshot(path.join(root, 'failure.png'))
          .catch(() => {})
        await browser
          .getUrl()
          .then((url) => t.diagnostic(`URL at failure: ${url}`))
          .catch(() => {})
        await readFile(preferencePath, 'utf8')
          .then((data) => t.diagnostic(`Preferences at failure: ${data}`))
          .catch(() => {})
      }
    } finally {
      try {
        await browser?.deleteSession()
      } finally {
        if (
          driver?.pid &&
          driver.exitCode === null &&
          driver.signalCode === null
        ) {
          const exited = once(driver, 'exit')
          // tauri-driver uses a Windows Job Object to kill its descendants.
          if (process.platform === 'win32') driver.kill()
          else process.kill(-driver.pid, 'SIGTERM')
          await exited
        }
        await driverLog?.close()
        if (hasFailed()) t.diagnostic(`E2E artifacts: ${root}`)
        else
          await rm(root, {
            recursive: true,
            force: true,
            maxRetries: 10,
            retryDelay: 200,
          })
      }
    }
  })

  await mkdir(path.dirname(preferencePath), { recursive: true })
  // VersionedPreferences v6. Existing preferences skip the setup page.
  const preference: VersionedPreference = {
    version: 6,
    data: {
      dataDirPath: path.join(root, 'assets'),
      theme: 'light',
      language: 'ja-JP',
      deleteOnImport: false,
      zipExtraction: true,
      useUnitypackageSelectedOpen: true,
      useTrashBin: true,
      updateChannel: 'Stable',
      ...options.preference,
    },
  }
  if (!options.setup)
    await writeFile(preferencePath, JSON.stringify(preference, null, 2))
  await options.initialData?.(root)
  const tempDir = path.join(root, 'temp')
  await mkdir(tempDir)

  const [port, nativePort] = await driverPorts()
  const args = [
    '--port',
    String(port),
    '--native-port',
    String(nativePort),
    '--native-driver',
    nativeDriver,
  ]
  const driverLog = await open(path.join(root, 'webdriver.log'), 'w')
  resources.driverLog = driverLog
  const driver = spawn(driverPath, args, {
    cwd: projectRoot,
    env: {
      ...process.env,
      E2E_ROOT: root,
      TEMP: tempDir,
      TMP: tempDir,
      TMPDIR: tempDir,
    },
    stdio: ['ignore', driverLog.fd, driverLog.fd],
    windowsHide: true,
    detached: process.platform !== 'win32',
  })
  resources.driver = driver
  driver.on('error', (error) => {
    driverError = error
  })

  const deadline = Date.now() + 15_000
  while (true) {
    if (driverError) throw driverError
    if (driver.exitCode !== null || driver.signalCode !== null) {
      throw new Error(
        `tauri-driver exited: ${await readFile(path.join(root, 'webdriver.log'), 'utf8')}`,
      )
    }
    try {
      const response = await fetch(`http://127.0.0.1:${port}/status`, {
        signal: AbortSignal.timeout(1000),
      })
      const status = (await response.json()) as { value: { ready: boolean } }
      if (response.ok && status.value.ready) break
    } catch {
      /* The native driver may still be starting. */
    }
    if (Date.now() > deadline)
      throw new Error('tauri-driver did not become ready')
    await setTimeout(100)
  }

  const tauriOptions: TauriCapabilities['tauri:options'] = { application }
  if (process.platform === 'win32') {
    // EdgeDriver looks for DevToolsActivePort in the profile it requests.
    tauriOptions.webviewOptions = { userDataFolder: path.join(root, 'webview') }
  }
  const capabilities: TauriCapabilities = { 'tauri:options': tauriOptions }

  const connect = async () => {
    const browser = await remote({
      hostname: '127.0.0.1',
      port,
      // Suppress WebDriver warning chatter while keeping errors visible.
      logLevel: 'error',
      connectionRetryCount: 0,
      connectionRetryTimeout: 30_000,
      waitforTimeout: 10_000,
      capabilities,
    })
    // Edge can attach to about:blank before Tauri navigates and React renders.
    // Give startup its own deadline, including when launching after a restart.
    resources.browser = browser
    await browser.waitUntil(
      async () =>
        browser.execute(() => Boolean(document.querySelector('#root > div'))),
      {
        timeout: 30_000,
        timeoutMsg: 'Application UI did not load after starting the session',
      },
    )
    return browser
  }
  const browser = await connect()
  return {
    browser,
    root,
    // A new WebDriver session launches a new Rust process with the same isolated data.
    restart: async () => {
      const previous = resources.browser!
      const processIdsPath = path.join(root, 'webview-pids')
      let processIds: number[] = []
      if (process.platform === 'win32') {
        await previous.waitUntil(
          () =>
            access(processIdsPath).then(
              () => true,
              () => false,
            ),
          {
            timeout: 5_000,
            timeoutMsg: 'WebView2 process IDs were not recorded',
          },
        )
        processIds = (await readFile(processIdsPath, 'utf8'))
          .split(',')
          .map(Number)
        if (
          processIds.length !== 2 ||
          processIds.some((pid) => !Number.isSafeInteger(pid) || pid <= 0)
        ) {
          throw new Error('Invalid WebView2 process IDs')
        }
      }
      await previous.deleteSession()
      resources.browser = undefined
      if (processIds.length) {
        // EdgeDriver reads the same profile on restart. Wait for its previous owners to exit.
        await Promise.all(processIds.map(waitForProcessExit))
        await rm(processIdsPath)
      }
      return connect()
    },
    readPreference: async () =>
      (
        JSON.parse(
          await readFile(preferencePath, 'utf8'),
        ) as VersionedPreference
      ).data,
  }
}
