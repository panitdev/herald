import { serwist } from '@serwist/vite'
import { defineConfig, loadEnv } from 'vite'
import tailwindcss from '@tailwindcss/vite'
import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import react from '@vitejs/plugin-react'
import path from 'node:path'

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), "")

  return {
    resolve: {
      // Mirrors tsconfig "@/*": ["./*"] — "@" maps to the ui/ root.
      alias: { '@': path.resolve(import.meta.dirname, '.') },
      // Deduplicate React so Bun's .bun symlink cache doesn't load a second copy
      // (19.2.5 from the cache vs 19.2.7 from packages/ui/node_modules) during SSR.
      dedupe: ['react', 'react-dom', 'react/jsx-runtime', 'react-i18next', 'i18next'],
    },
    ssr: {
      // Force Vite to bundle these for SSR so their react import goes through
      // Vite's resolver (which respects dedupe) rather than Node's native resolution
      // following Bun's .bun symlinks to a mismatched React version.
      // Charlotte is bundled for the same reason, and because @charlotte-ui/dialog
      // imports @squircle-js/react, whose package.json says "type": "module" but
      // whose `main` is CommonJS — Node's native import can't see its named
      // exports, while Vite's resolver picks the ESM `module` entry.
      noExternal: ['@panit/surge-auth-react', '@jsr/panit__surge-auth-react', 'react-i18next', 'i18next', /^@charlotte-ui\//, '@squircle-js/react'],
    },
    server: {
      // Keep AGENTS.md's https://localhost.panit.dev browser-testing flow working.
      host: true,
      port: Number(env.PORT),
      allowedHosts: ['localhost.panit.dev'],
      proxy: {
        '/api': {
          target: 'http://127.0.0.1:8787',
          changeOrigin: true,
        },
      },
    },
    plugins: [
      tailwindcss(),
      tanstackStart(),
      react(),
      ...serwist({
        type: 'module',
        swSrc: 'src/sw.ts',
        swDest: 'client/sw.js',
        globDirectory: 'dist/client',
      }),
    ],
  }
})
