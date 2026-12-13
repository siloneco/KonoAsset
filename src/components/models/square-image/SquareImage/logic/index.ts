import { commands } from '@/lib/bindings'
import { convertFileSrc } from '@tauri-apps/api/core'

export const imageSrc = (filename: string) => {
  return convertFileSrc(filename, 'konoasset-image')
}

type LoadImageFromUrlProps = {
  url: string
  setLoading: (loading: boolean) => void
  setSrc: (src: string | undefined) => void
}

export const loadImageFromUrl = async ({
  url,
  setLoading,
  setSrc,
}: LoadImageFromUrlProps): Promise<string | null> => {
  // Delay the loading state to prevent flickering
  const timeout = setTimeout(() => setLoading(true), 100)

  try {
    const result = await commands.resolvePximgFilename(url)

    if (result.status === 'error') {
      console.error(result.error)
      return null
    }

    const filename = result.data

    setSrc(imageSrc(filename))

    return filename
  } finally {
    clearTimeout(timeout)
    setLoading(false)
  }
}
