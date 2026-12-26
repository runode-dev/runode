//! 用 Virtualization.framework 开关一台虚拟机，连它的 vsock。

use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSArray, NSError, NSFileHandle, NSProcessInfo, NSString, NSURL};
use objc2_virtualization::{
    VZDirectoryShare, VZDiskImageCachingMode, VZDiskImageStorageDeviceAttachment, VZDiskImageSynchronizationMode,
    VZFileHandleSerialPortAttachment, VZGenericPlatformConfiguration, VZLinuxBootLoader, VZLinuxRosettaAvailability,
    VZLinuxRosettaDirectoryShare, VZMACAddress, VZNATNetworkDeviceAttachment, VZSharedDirectory,
    VZSingleDirectoryShare, VZStorageDeviceConfiguration, VZVirtioBlockDeviceConfiguration,
    VZVirtioConsoleDeviceSerialPortConfiguration, VZVirtioEntropyDeviceConfiguration,
    VZVirtioFileSystemDeviceConfiguration, VZVirtioNetworkDeviceConfiguration, VZVirtioSocketConnection,
    VZVirtioSocketDevice, VZVirtioSocketDeviceConfiguration, VZVirtualMachine, VZVirtualMachineConfiguration,
    VZVirtualMachineDelegate,
};

use crate::wire::{self, Open, write_line};

/// 连虚拟机里的端口最多等多久。
const CONNECT_LIMIT: Duration = Duration::from_secs(5);

/// 一台虚拟机什么样。
pub struct Config<'a> {
    pub cpus: usize,
    /// 内存，字节数。用到多少才向系统要多少，关机才还。
    pub memory: u64,
    pub kernel: &'a Path,
    pub initrd: &'a Path,
    /// 只读的根文件系统。
    pub root: &'a Path,
    /// 数据盘。
    pub data: &'a Path,
    /// 数据盘上的文件系统该有多大，GB。
    pub disk: u32,
    /// 网卡的 MAC 地址，写成 `random_address` 给的那样。
    pub network_address: &'a str,
    /// 控制台的输出写到哪里。
    pub console: File,
    pub shares: Vec<Directory>,
    /// Rosetta 用哪个标签共享进去，为空就不共享。
    pub rosetta: Option<&'a str>,
}

/// 共享进去的一个目录。
pub struct Directory {
    pub tag: String,
    pub path: PathBuf,
    pub read_only: bool,
}

/// 一台开着的虚拟机。它的方法都只能在 `queue` 上叫。
pub struct Machine {
    vm: Retained<VZVirtualMachine>,
    /// 虚拟机只弱引用它。
    _delegate: Retained<Delegate>,
    queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: `vm` 只在 `queue` 这个串行队列上用；别的线程只拿着、放掉它，引用计数是原子的。
unsafe impl Send for Machine {}
// SAFETY: 同上。
unsafe impl Sync for Machine {}

/// 带到 `queue` 上的指针。
struct OnQueue<T>(T);

// SAFETY: 里面的对象只在 `queue` 上用。
unsafe impl<T> Send for OnQueue<T> {}

impl<T> OnQueue<T> {
    /// 整个地拿走，闭包才会连着 `Send` 的外壳一起捕获。
    fn take(self) -> T {
        self.0
    }
}

struct Ivars {
    /// 停了的时候说一声，不正常停的带着原因。
    stopped: mpsc::Sender<Option<String>>,
}

define_class!(
    // SAFETY: 父类是 NSObject，没有实现 Drop。
    #[unsafe(super(NSObject))]
    #[name = "RunodeVmDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: NSObjectProtocol 没有额外的要求。
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: 方法的签名照协议的声明。
    unsafe impl VZVirtualMachineDelegate for Delegate {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn stopped(&self, _vm: &VZVirtualMachine) {
            let _ = self.ivars().stopped.send(None);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn failed(&self, _vm: &VZVirtualMachine, error: &NSError) {
            let _ = self.ivars().stopped.send(Some(describe(error)));
        }
    }
);

impl Delegate {
    fn new(stopped: mpsc::Sender<Option<String>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { stopped });
        // SAFETY: NSObject 的 init 没有参数，返回初始化好的对象。
        unsafe { msg_send![super(this), init] }
    }
}

fn describe(error: &NSError) -> String {
    let reason = error.localizedFailureReason().map(|reason| format!(" {reason}")).unwrap_or_default();
    format!("{}{reason}", error.localizedDescription())
}

fn failed(error: &NSError) -> io::Error {
    io::Error::other(describe(error))
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// 这台电脑上能不能跑虚拟机。
pub fn supported() -> bool {
    // SAFETY: 类方法，没有前提。
    unsafe { VZVirtualMachine::isSupported() }
}

/// 这台电脑有几个核、多少内存（GB）。
pub fn computer() -> (u32, u32) {
    let computer = NSProcessInfo::processInfo();
    let memory = computer.physicalMemory() >> 30;
    (computer.processorCount().try_into().unwrap_or(1), memory.try_into().unwrap_or(1))
}

/// Rosetta 装没装，能不能给 Linux 用。
pub fn has_rosetta() -> bool {
    // SAFETY: 类方法，没有前提。
    unsafe { VZLinuxRosettaDirectoryShare::availability() == VZLinuxRosettaAvailability::Installed }
}

/// 随机挑一个自己用的 MAC 地址。
pub fn random_address() -> String {
    // SAFETY: 类方法，没有前提。
    unsafe { VZMACAddress::randomLocallyAdministeredAddress().string() }.to_string()
}

impl Machine {
    /// 开机，内核跑起来了才返回。停机时 `stopped` 收到一句，出错停的带着原因。
    pub fn boot(config: Config, stopped: mpsc::Sender<Option<String>>) -> io::Result<Self> {
        let configuration = configure(config)?;
        let queue = DispatchQueue::new("dev.runode.vm", None);
        // SAFETY: 配置核对过；`queue` 是串行的。
        let vm =
            unsafe { VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), &configuration, &queue) };
        let machine = Self { vm, _delegate: Delegate::new(stopped), queue };
        let (vm, delegate) = (OnQueue(machine.vm.clone()), OnQueue(machine._delegate.clone()));
        let (told, started) = mpsc::channel();
        machine.queue.exec_async(move || {
            let (vm, delegate) = (vm.take(), delegate.take());
            let done = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: 框架给的是空指针或者活着的 NSError。
                let _ = told.send(unsafe { error.as_ref() }.map_or(Ok(()), |error| Err(failed(error))));
            });
            // SAFETY: 在虚拟机自己的队列上叫；`Machine` 拿着 `delegate`。
            unsafe {
                vm.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                vm.startWithCompletionHandler(&done);
            }
        });
        started.recv().map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))??;
        Ok(machine)
    }

    /// 连进虚拟机，接到 `open` 说的地方。
    pub fn connect(&self, open: &Open) -> io::Result<UnixStream> {
        let stream = self.dial(wire::PORT)?;
        write_line(&stream, open)?;
        Ok(stream)
    }

    /// 管着整台机器的那条连接，读和写的两头。内核还没开好时连不上。
    pub fn control(&self) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
        let stream = self.connect(&Open::Control)?;
        Ok((Box::new(stream.try_clone()?), Box::new(stream)))
    }

    /// 连虚拟机里的 vsock 端口。
    fn dial(&self, port: u32) -> io::Result<UnixStream> {
        let (told, connected) = mpsc::channel();
        let vm = OnQueue(self.vm.clone());
        self.queue.exec_async(move || {
            let vm = vm.take();
            let done = RcBlock::new(move |connection: *mut VZVirtioSocketConnection, error: *mut NSError| {
                // SAFETY: 两个指针都是空的，或者指着活着的对象。
                let result = match unsafe { (connection.as_ref(), error.as_ref()) } {
                    (Some(connection), _) => duplicate(connection),
                    (None, Some(error)) => Err(failed(error)),
                    (None, None) => Err(io::ErrorKind::ConnectionRefused.into()),
                };
                let _ = told.send(result);
            });
            // SAFETY: 在虚拟机自己的队列上叫；配置里只有一个 socket 设备，就是这个类。
            unsafe {
                let Some(device) = vm.socketDevices().firstObject() else { return };
                Retained::cast_unchecked::<VZVirtioSocketDevice>(device).connectToPort_completionHandler(port, &done);
            }
        });
        connected.recv_timeout(CONNECT_LIMIT).map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    /// 直接断电。里面没来得及存的就没了，只在好好关机关不掉时用。
    pub fn cut_power(&self) {
        let vm = OnQueue(self.vm.clone());
        self.queue.exec_async(move || {
            let vm = vm.take();
            // SAFETY: 在虚拟机自己的队列上叫。
            unsafe {
                if vm.canStop() {
                    vm.stopWithCompletionHandler(&RcBlock::new(|_: *mut NSError| {}));
                }
            }
        });
    }
}

/// 连接对象一放掉就关它的描述符，所以另复制一份。
fn duplicate(connection: &VZVirtioSocketConnection) -> io::Result<UnixStream> {
    // SAFETY: 连接对象活着时描述符开着。
    let fd: OwnedFd = unsafe { BorrowedFd::borrow_raw(connection.fileDescriptor()) }.try_clone_to_owned()?;
    Ok(UnixStream::from(fd))
}

fn configure(config: Config) -> io::Result<Retained<VZVirtualMachineConfiguration>> {
    // SAFETY: 都是照文档建配置对象，`validateWithError` 核对过才交出去。
    unsafe {
        let vm = VZVirtualMachineConfiguration::new();
        vm.setCPUCount(config.cpus);
        vm.setMemorySize(config.memory);
        vm.setPlatform(&VZGenericPlatformConfiguration::new());

        let boot = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &file_url(config.kernel));
        boot.setInitialRamdiskURL(Some(&file_url(config.initrd)));
        // 虚拟设备够得着所有内存，用不着给够不着的设备留的 64 MB 中转区。
        let line = format!("console=hvc0 quiet swiotlb=noforce {}{}", wire::DISK, config.disk);
        boot.setCommandLine(&NSString::from_str(&line));
        vm.setBootLoader(Some(&boot));

        let disks = [disk(config.root, true)?, disk(config.data, false)?];
        vm.setStorageDevices(&NSArray::from_retained_slice(&disks));

        let network = VZVirtioNetworkDeviceConfiguration::new();
        network.setAttachment(Some(&VZNATNetworkDeviceAttachment::new()));
        let address = NSString::from_str(config.network_address);
        let address = VZMACAddress::initWithString(VZMACAddress::alloc(), &address)
            .ok_or_else(|| io::Error::other("the network address is not a MAC address"))?;
        network.setMACAddress(&address);
        vm.setNetworkDevices(&NSArray::from_retained_slice(&[Retained::into_super(network)]));
        let socket = VZVirtioSocketDeviceConfiguration::new();
        vm.setSocketDevices(&NSArray::from_retained_slice(&[Retained::into_super(socket)]));
        let entropy = VZVirtioEntropyDeviceConfiguration::new();
        vm.setEntropyDevices(&NSArray::from_retained_slice(&[Retained::into_super(entropy)]));

        let mut shares = Vec::new();
        for directory in &config.shares {
            let shared = VZSharedDirectory::initWithURL_readOnly(
                VZSharedDirectory::alloc(),
                &file_url(&directory.path),
                directory.read_only,
            );
            let share = VZSingleDirectoryShare::initWithDirectory(VZSingleDirectoryShare::alloc(), &shared);
            shares.push(shared_as(&directory.tag, &Retained::into_super(share)));
        }
        if let Some(tag) = config.rosetta {
            let share = VZLinuxRosettaDirectoryShare::initWithError(VZLinuxRosettaDirectoryShare::alloc());
            shares.push(shared_as(tag, &Retained::into_super(share.map_err(|err| failed(&err))?)));
        }
        let shares: Vec<_> = shares.into_iter().map(Retained::into_super).collect();
        vm.setDirectorySharingDevices(&NSArray::from_retained_slice(&shares));

        let console = std::os::fd::IntoRawFd::into_raw_fd(config.console);
        let console = NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), console, true);
        let output = VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
            VZFileHandleSerialPortAttachment::alloc(),
            None,
            Some(&console),
        );
        let serial = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        serial.setAttachment(Some(&output));
        vm.setSerialPorts(&NSArray::from_retained_slice(&[Retained::into_super(serial)]));

        vm.validateWithError().map_err(|err| failed(&err))?;
        Ok(vm)
    }
}

/// # Safety
///
/// `path` 是一个磁盘文件，虚拟机开着时没有别人改它。
unsafe fn disk(path: &Path, read_only: bool) -> io::Result<Retained<VZStorageDeviceConfiguration>> {
    // SAFETY: 由调用方担保。
    unsafe {
        // 系统自己挑缓存方式时，写得多会弄坏 ext4；断电时丢几秒没关系，每次都刷到盘面太慢。
        let attachment =
            VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &file_url(path),
                read_only,
                VZDiskImageCachingMode::Cached,
                VZDiskImageSynchronizationMode::Fsync,
            )
            .map_err(|err| failed(&err))?;
        let device = VZVirtioBlockDeviceConfiguration::initWithAttachment(
            VZVirtioBlockDeviceConfiguration::alloc(),
            &attachment,
        );
        Ok(Retained::into_super(device))
    }
}

fn shared_as(tag: &str, share: &VZDirectoryShare) -> Retained<VZVirtioFileSystemDeviceConfiguration> {
    // SAFETY: 标签由这个 crate 定，不长于框架的上限。
    unsafe {
        let device = VZVirtioFileSystemDeviceConfiguration::initWithTag(
            VZVirtioFileSystemDeviceConfiguration::alloc(),
            &NSString::from_str(tag),
        );
        device.setShare(Some(share));
        device
    }
}
