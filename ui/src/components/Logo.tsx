import compassIcon from '../assets/compass.svg?raw'

export function Logo() {
  return (
    <span
      aria-hidden="true"
      data-logo=""
      className="pointer-events-none absolute top-4 left-[18px] size-6 text-muted [&>svg]:size-full"
      dangerouslySetInnerHTML={{ __html: compassIcon }}
    />
  )
}

export function LogoPlace() {
  return <span aria-hidden="true" className="size-6 shrink-0" />
}
