import { LINUX } from './platform.ts'

export function serviceSentence(code: string | null, linux = LINUX): string {
  switch (code) {
    case 'service.not_running':
      return linux
        ? "The Compass service isn't running. Start it with sudo systemctl start compass, then retry."
        : "The Compass service isn't running. Start it with compass service start as administrator, then retry."
    case 'service.not_responding':
      return "The Compass service isn't responding. Retry in a moment."
    case 'service.refused':
      return "Compass doesn't trust the connection to its service."
    default:
      return "Compass couldn't connect to its service. Retry in a moment."
  }
}
