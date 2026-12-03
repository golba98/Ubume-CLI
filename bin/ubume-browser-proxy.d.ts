export function createBrowserProxy(allowed: () => boolean): Promise<{
  url: string;
  username: string;
  password: string;
  close: () => Promise<void>;
}>;
