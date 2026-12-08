package view

import "fmt"

type Names struct {
	Page     string
	Layout   string
	Template string
	Error    string
	NotFound string
	Loading  string
	Metadata string
}

type Toolchain struct {
	Name    string
	Version string
}

type Import struct {
	Path    string
	Name    string
	As      string
	Default bool
}

type Wrapper struct {
	Import
	Key      string
	Template bool
}

type Metadata struct {
	Import
	Generate bool
}

type ViewOutput struct {
	Main    string
	Pending string
	Ext     string
}

type Spec struct {
	Page              Import
	Wrappers          []Wrapper
	Errors            []Import
	NotFound          *Import
	Loading           *Import
	Metadata          []Metadata
	MetadataUsesProps bool
	NotFoundPage      bool
}

type Framework interface {
	Name() string
	Extension() string
	DefaultExports() bool
	ViewExtensions() []string
	Names() Names
	Preamble(devPrefix string) string
	HydrationScript() string
	EntryFiles(id string) (client, server string)
	MountEntry(source string) string
	HydrateEntry(source string) string
	ServerEntry(source string) string
	NavigationRuntime() string
	NavigationAPI() string
	NavigationAPIFile() string
	NavigationFiles() map[string]string
	ViewModule(spec Spec) (ViewOutput, error)
	MetadataModule() string
	Toolchain(dir string) (Toolchain, error)
	SupportedVersion(version string) bool
}

func Default() Framework {
	return React{}
}

func Detect(dir string) Framework {
	switch {
	case Declares(dir, "svelte"):
		return Svelte{}
	case Declares(dir, "solid-js"):
		return Solid{}
	default:
		return React{}
	}
}

func DetectAll(dir string) []Framework {
	var frameworks []Framework
	switch {
	case Declares(dir, "react"):
		frameworks = append(frameworks, React{})
	case Declares(dir, "solid-js"):
		frameworks = append(frameworks, Solid{})
	}
	if Declares(dir, "svelte") {
		frameworks = append(frameworks, Svelte{})
	}
	if len(frameworks) == 0 {
		return []Framework{React{}}
	}
	return frameworks
}

func For(name string) (Framework, error) {
	switch name {
	case "", "react":
		return React{}, nil
	case "solid":
		return Solid{}, nil
	case "svelte":
		return Svelte{}, nil
	default:
		return nil, fmt.Errorf("bifrost: unsupported view framework %q", name)
	}
}
