import { defineConfig } from 'vite';

export default defineConfig({
  build: {
    target: 'esnext',
    outDir: 'dist',
    emptyOutDir: true,
  },
  server: {
    port: 5173,
    proxy: {
      '/ws': {
        target: 'ws://127.0.0.1:8086',
        ws: true,
      },
      '/health': {
        target: 'http://127.0.0.1:8086',
      },
    },
  },
});
