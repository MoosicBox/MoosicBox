# Tests in this repository

- Write an async test with `#[switchy_async::test]`, or `#[test_log::test(switchy_async::test)]` where
  the package uses `test_log`. A `#[tokio::test]` does not run on simulated time and tasks.
- When the package is built with `simulator`, time, files and the network are simulated. A test that
  cannot work that way says so: `switchy_async::test(real_time)`, `(real_fs)`, both, or
  `(no_simulator)`, which leaves the test out of such builds. Use them only for a reason that you can
  name.
- Tests of one program run at the same time. Those that use the same static, environment variable or
  other state of the process need `#[serial]` from `serial_test`, if the package has it. Better is a
  test that shares nothing.
- Give each test that writes files a directory of its own, from `switchy_fs::tempdir` or
  `moosicbox_config::get_tests_dir_path`, whichever the package uses.
