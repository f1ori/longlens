blueprint_compiler = find_program('blueprint-compiler')

blueprints = []
foreach name : [
  'certificate_dialog',
  'destination_dialog',
  'destination_row',
  'destinations_page',
  'fullscreen_bar',
  'password_dialog',
  'theme_selector',
  'transfer_bar',
  'window',
]
  blueprints += custom_target(name + '.ui',
    input: name + '.blp',
    output: name + '.ui',
    command: [blueprint_compiler, 'compile', '--minify', '--output', '@OUTPUT@', '@INPUT@'],
  )
endforeach
