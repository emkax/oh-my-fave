import { contextBridge, ipcRenderer } from 'electron';

contextBridge.exposeInMainWorld('ohmyfaveDesktop', {
  pickFolder: async (): Promise<string | null> => {
    const picked = await ipcRenderer.invoke('ohmyfave:pick-folder');
    return typeof picked === 'string' && picked.length > 0 ? picked : null;
  },
});
