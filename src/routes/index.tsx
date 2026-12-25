import { LoadErrorPage } from '@/pages/LoadError'
import { TopPage } from '@/pages/Top'
import { commands } from '@/lib/bindings'
import { createFileRoute, redirect } from '@tanstack/react-router'

export const Route = createFileRoute('/')({
  loader: async () => {
    const result = await commands.requireInitialSetup()
    if (result.status === 'ok' && result.data) {
      throw redirect({
        to: '/setup',
      })
    }

    const loadStatus = await commands.getLoadStatus()
    if (loadStatus.status === 'error') {
      return {
        success: false,
        preferenceLoaded: false,
        message: loadStatus.error,
      }
    }
    return loadStatus.data
  },
  gcTime: 0,
  component: RouteComponent,
})

function RouteComponent() {
  const result = Route.useLoaderData()

  if (result.success) {
    return <TopPage />
  }

  const error = result.message !== null ? result.message : 'Unknown error'

  return (
    <LoadErrorPage preferenceLoaded={result.preferenceLoaded} error={error} />
  )
}
