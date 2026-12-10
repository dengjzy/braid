import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { viteSingleFile } from 'vite-plugin-singlefile';

export default defineConfig({
  plugins: [
    {
      name: 'braid-offline-react-errors',
      apply: 'build',
      enforce: 'pre',
      transform(source, id) {
        if (!/\/react-dom\/cjs\/react-dom(?:-client)?\.production\.js$/.test(id)) return;
        // Keep React's diagnostic code and arguments available on an offline machine.
        return source.replace(/^function formatProdErrorMessage\(code\) \{[\s\S]*?^\}/m,
          `function formatProdErrorMessage(code, ...args) {
            return ["React error #" + code, ...args].join(" · ");
          }`);
      },
    },
    react(),
    viteSingleFile(),
    {
      name: 'braid-embedded-page',
      apply: 'build',
      generateBundle: {
        order: 'post',
        handler(_options, bundle) {
          const page = bundle['index.html'];
          if (page?.type !== 'asset' || Object.keys(bundle).length !== 1) {
            this.error('The Braid WebUI must build to exactly one HTML asset.');
          }
          const html = typeof page.source === 'string' ? page.source : new TextDecoder().decode(page.source);
          const namespaces = /http:\/\/www\.w3\.org\/(?:2000\/svg|1998\/Math\/MathML|1999\/xlink|XML\/1998\/namespace)(?=['"])/g;
          if (/https?:\/\//i.test(html.replace(namespaces, ''))) {
            this.error('The embedded WebUI contains an external URL.');
          }
          delete bundle['index.html'];
          page.fileName = 'webui_page.html';
          bundle[page.fileName] = page;
        },
      },
    },
  ],
  publicDir: false,
  build: {
    target: 'es2022',
    modulePreload: false,
    outDir: '../crates/braid-core/src',
    emptyOutDir: false,
  },
  server: { proxy: { '/api': 'http://127.0.0.1:7735' } },
});
