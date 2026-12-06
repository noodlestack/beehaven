declare module "guacamole-common-js" {
  export interface GuacamoleDisplay {
    getElement(): HTMLElement;
    getWidth(): number;
    getHeight(): number;
    scale(factor: number): void;
  }

  export class WebSocketTunnel {
    constructor(tunnelURL: string);
  }

  export class Client {
    constructor(tunnel: WebSocketTunnel);
    getDisplay(): GuacamoleDisplay;
    connect(data?: string): void;
    disconnect(): void;
    sendMouseState(state: unknown): void;
    sendKeyEvent(pressed: number, keysym: number): void;
    onerror: ((status: { code: number; message?: string }) => void) | null;
    onstatechange: ((state: number) => void) | null;
  }

  export class Mouse {
    constructor(element: HTMLElement);
    onmousedown: ((state: unknown) => void) | null;
    onmouseup: ((state: unknown) => void) | null;
    onmousemove: ((state: unknown) => void) | null;
  }

  export class Keyboard {
    constructor(element: HTMLElement | Document);
    onkeydown: ((keysym: number) => boolean | void) | null;
    onkeyup: ((keysym: number) => void) | null;
  }

  export class SessionRecording {
    constructor(source: Blob);
    getDisplay(): GuacamoleDisplay;
    getDuration(): number;
    getPosition(): number;
    isPlaying(): boolean;
    play(): void;
    pause(): void;
    seek(position: number, callback?: () => void): void;
    abort(): void;
    onload: (() => void) | null;
    onplay: (() => void) | null;
    onpause: (() => void) | null;
    onseek: ((position: number) => void) | null;
  }

  const Guacamole: {
    WebSocketTunnel: typeof WebSocketTunnel;
    Client: typeof Client;
    Mouse: typeof Mouse;
    Keyboard: typeof Keyboard;
    SessionRecording: typeof SessionRecording;
  };
  export default Guacamole;
}
