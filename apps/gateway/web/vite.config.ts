import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: Object.fromEntries(['/api', '/brand', '/manifest.webmanifest', '/icon.svg'].map(path => [path, 'http://127.0.0.1:8080'])),
  },
  build: {
    outDir: '../assets',
    emptyOutDir: false,
    cssCodeSplit: false,
    license: { fileName: 'licenses.txt' },
    rollupOptions: {
      output: { entryFileNames: 'app.js', chunkFileNames: 'telemetry.js', assetFileNames: 'app.[ext]' },
    },
  },
});
