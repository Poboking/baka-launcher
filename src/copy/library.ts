// 库页展开面板（时长统计 / 口上资源）的文案：按当前语言从共享字典读取。
import { getBundle, type LibraryDoc } from './locale';

type LibraryPanel = LibraryDoc['libraryPanel'];

export const libraryCopy = new Proxy({} as LibraryPanel, {
  get(_target, key: string) {
    return (getBundle().library.libraryPanel as Record<string, unknown>)[key];
  },
});