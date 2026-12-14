pkgdatadir = get_option('prefix') / get_option('datadir') / meson.project_name()
gnome = import('gnome')


vcs_tag = run_command('git', 'rev-parse', '--short', 'HEAD', check: false).stdout().strip()
if vcs_tag == ''
  vcs_tag = 'devel'
endif

conf = configuration_data()
conf.set_quoted('APP_ID', application_id)
conf.set_quoted('APP_NAME', app_name)
conf.set_quoted('VERSION', meson.project_version())
conf.set_quoted('PROFILE', profile)
conf.set_quoted('VCS_TAG', vcs_tag)
conf.set_quoted('GETTEXT_PACKAGE', 'longlens')
conf.set_quoted('LOCALEDIR', get_option('prefix') / get_option('localedir'))
conf.set_quoted('PKGDATADIR', pkgdatadir)
conf.set_quoted('METAINFO_PATH', '/de/f1ori/longlens/' + application_id + '.metainfo.xml')

configure_file(
    input: 'config.rs.in',
    output: 'config.rs',
    configuration: conf
)

# Copy the config.rs output to the source directory.
run_command(
  'cp',
  meson.project_build_root() / 'src' / 'config.rs',
  meson.project_source_root() / 'src' / 'config.rs',
  check: true
)

cargo_bin  = find_program('cargo')
cargo_opt  = [ '--manifest-path', meson.project_source_root() / 'Cargo.toml' ]
cargo_opt += [ '--target-dir', meson.project_build_root()  / 'src' ]
cargo_env  = [ 'CARGO_HOME=' + meson.project_build_root()  / 'cargo-home' ]

if get_option('buildtype') == 'release'
  cargo_opt += [ '--release' ]
  rust_target = 'release'
else
  rust_target = 'debug'
endif

cargo_build = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: [meson.project_name(), 'longlens-search-provider'],
  console: true,
  install: true,
  install_dir: [get_option('bindir'), get_option('bindir')],
  command: [
    'env', cargo_env,
    cargo_bin, 'build', '--workspace',
    cargo_opt,
    '&&', 'cp', 'src' / rust_target / meson.project_name(), '@OUTPUT0@',
    '&&', 'cp', 'src' / rust_target / 'longlens-search-provider', '@OUTPUT1@',
  ]
)

test(
  'cargo-test',
  find_program('env'),
  args: [ cargo_env, cargo_bin, 'test', '--workspace', cargo_opt ],
  is_parallel: false,
  timeout: 300,
)
